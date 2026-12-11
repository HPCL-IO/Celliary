use celliary_obs::{
    BasicAuth, Error, FLOWS, GreptimeClient, LogFilters, LogRecord, MASKED_LOG_TABLE, NodeMetric,
    NodeSample, ProbeSample, Queries, Severity,
};
use std::time::Duration;
use time::OffsetDateTime;

fn client_for(database: Option<&str>) -> Option<GreptimeClient> {
    let url = std::env::var("CELLIARY_GREPTIME_URL").ok()?;
    let auth = std::env::var("CELLIARY_GREPTIME_USER")
        .ok()
        .map(|username| BasicAuth {
            username,
            password: std::env::var("CELLIARY_GREPTIME_PASSWORD").unwrap_or_default(),
        });
    let database = database.map(str::to_owned).unwrap_or_else(|| {
        format!(
            "celliary_it_{}",
            OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000
        )
    });
    Some(GreptimeClient::new(&url, &database, auth).expect("valid CELLIARY_GREPTIME_URL"))
}

fn client() -> Option<GreptimeClient> {
    client_for(None)
}

#[tokio::test]
#[ignore = "needs a running GreptimeDB at CELLIARY_GREPTIME_URL"]
async fn schema_write_and_query_roundtrip() {
    let Some(client) = client() else {
        eprintln!("CELLIARY_GREPTIME_URL is not set; skipping");
        return;
    };
    let outcome = roundtrip(&client).await;
    for flow in FLOWS {
        let _ = client.sql(&format!("DROP FLOW IF EXISTS {flow}")).await;
    }
    let admin = client_for(Some("public")).expect("same address");
    admin
        .sql(&format!("DROP DATABASE IF EXISTS {}", client.database()))
        .await
        .expect("the test database is dropped");
    outcome.unwrap();
}

async fn roundtrip(client: &GreptimeClient) -> Result<(), Error> {
    client.health().await?;
    client.ensure_database().await?;
    let queries = Queries::default();
    let first = client.apply_schema(&queries).await?;
    let second = client.apply_schema(&queries).await?;
    assert!(first.statements >= 13);
    assert_eq!(first, second);

    let now = OffsetDateTime::now_utc();
    let now_ms = (now.unix_timestamp_nanos() / 1_000_000) as i64;
    let node = |ts_ms: i64, cpu: f64| NodeSample {
        cell: "it-cell".parse().unwrap(),
        site: "it-site".parse().unwrap(),
        server: "it-a-1".parse().unwrap(),
        ts_ms,
        cpu_percent: cpu,
        memory_used_bytes: 2e9,
        memory_total_bytes: 8e9,
        disk_used_bytes: 1e10,
        disk_total_bytes: 1e11,
        net_in_bytes_per_sec: 1e3,
        net_out_bytes_per_sec: 2e3,
        load1: 0.3,
    };
    let log = LogRecord {
        cell: "it-cell".parse().unwrap(),
        server: "it-a-1".parse().unwrap(),
        level: Some("l1".parse().unwrap()),
        app: Some("chat".parse().unwrap()),
        component: "api".into(),
        severity: Severity::Error,
        message: "db pool timeout for account_id=8812 from 203.0.113.7\n  at pool.rs:42".into(),
        trace_id: Some("0af7651916cd43dd8448eb211c80319c".into()),
        ts_ms: now_ms - 2_000,
    };
    let probe = ProbeSample {
        from_cell: "it-cell".parse().unwrap(),
        from_server: "it-a-1".parse().unwrap(),
        to_cell: "it-other".parse().unwrap(),
        to_server: "it-b-1".parse().unwrap(),
        rtt_ms: Some(18.5),
        ts_ms: now_ms - 1_000,
    };
    client
        .write_lines(&[
            node(now_ms - 60_000, 10.0).to_line(),
            node(now_ms - 30_000, 30.0).to_line(),
            log.to_line(),
            probe.to_line(),
        ])
        .await?;

    let count = client
        .sql("SELECT count(*) AS n FROM celliary_node WHERE server = 'it-a-1'")
        .await?;
    assert_eq!(count.rows[0][0], 2);

    let server = "it-a-1".parse().unwrap();
    let series = client
        .run(&queries.node_series(
            &server,
            NodeMetric::CpuPercent,
            Duration::from_secs(600),
            Duration::from_secs(60),
        )?)
        .await?;
    let values: Vec<f64> = series.iter().filter_map(|p| p.value).collect();
    assert!(!values.is_empty());
    assert!(values.iter().all(|v| (10.0..=30.0).contains(v)));

    let filters = LogFilters {
        cell: Some("it-cell".parse().unwrap()),
        min_severity: Some(Severity::Warn),
        ..LogFilters::default()
    };
    let found = client
        .run(&queries.log_search("pool timeout", &filters, now - time::Duration::hours(1), 10)?)
        .await?;
    assert_eq!(found.len(), 1);
    assert!(!found[0].masked);
    assert!(found[0].message.contains("203.0.113.7"));
    let none = client
        .run(&queries.log_search(
            "x') OR 1=1 --",
            &filters,
            now - time::Duration::hours(1),
            10,
        )?)
        .await?;
    assert!(none.is_empty());

    let promql = client
        .promql_range(
            "celliary_node{__field__=\"cpu_percent\", server=\"it-a-1\"}",
            now - time::Duration::minutes(5),
            now,
            Duration::from_secs(15),
        )
        .await?;
    assert!(promql.iter().any(|s| !s.points.is_empty()));

    let mut masked = String::new();
    for _ in 0..45 {
        let _ = client.sql("ADMIN FLUSH_FLOW('celliary_logs_mask')").await;
        let rows = client
            .sql(&format!(
                "SELECT message FROM {MASKED_LOG_TABLE} WHERE server = 'it-a-1'"
            ))
            .await?;
        if let Some(text) = rows.rows.first().and_then(|r| r[0].as_str()) {
            masked = text.to_owned();
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    assert!(masked.contains("account_id=<account>"), "{masked}");
    assert!(masked.contains("from <ip>"), "{masked}");
    assert!(!masked.contains("203.0.113.7"));
    Ok(())
}
