use celliary_obs::{Error, LogFilters, NodeMetric, PromSeries, Queries, QueryResult, SpanStatus};
use std::time::Duration;
use time::OffsetDateTime;

fn fixture(name: &str) -> QueryResult {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    QueryResult::from_response(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn at_nanos(n: i128) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(n).unwrap()
}

#[test]
fn select_response_parses() {
    let result = fixture("sql_select.json");
    let names: Vec<&str> = result.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["host", "ts", "cpu", "memory"]);
    assert_eq!(result.columns[1].data_type, "TimestampMillisecond");
    assert_eq!(result.rows.len(), 3);
    assert_eq!(result.rows[0][1], 1_667_446_797_450_i64);
    assert_eq!(result.execution_time_ms, Some(0));
    assert_eq!(result.affected_rows, None);
    assert_eq!(result.column_index("cpu"), Some(2));
}

#[test]
fn write_response_parses() {
    let result = fixture("sql_affected.json");
    assert_eq!(result.affected_rows, Some(3));
    assert!(result.columns.is_empty() && result.rows.is_empty());
}

#[test]
fn error_body_becomes_an_error() {
    let body = include_str!("fixtures/sql_error.json");
    match QueryResult::from_response(body) {
        Err(Error::Status { code, message, .. }) => {
            assert_eq!(code, Some(4001));
            assert!(message.contains("Table not found"));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        QueryResult::from_response("<html>"),
        Err(Error::Decode(_))
    ));
    let ragged = r#"{"output":[{"records":{"schema":{"column_schemas":[{"name":"a","data_type":"Int64"}]},"rows":[[1,2]]}}]}"#;
    assert!(matches!(
        QueryResult::from_response(ragged),
        Err(Error::Decode(_))
    ));
}

#[test]
fn services_red_parses() {
    let q = Queries::default()
        .services_red(Duration::from_secs(3600))
        .unwrap();
    let red = q.parse(&fixture("services_red.json")).unwrap();
    assert_eq!(red.len(), 3);
    assert_eq!(red[0].service.as_deref(), Some("chat-api"));
    assert_eq!(red[0].requests, 72_000);
    assert_eq!(red[0].requests_per_sec, 20.0);
    assert_eq!(red[0].error_rate, 0.005);
    assert_eq!(red[0].p95_ms, Some(48.9));
    assert_eq!(red[1].error_rate, 0.0);
    assert_eq!(red[2].service, None);
    assert_eq!(red[2].p99_ms, None);
    assert_eq!(red[2].error_rate, 1.0);
}

#[test]
fn service_map_parses() {
    let q = Queries::default()
        .service_map(Duration::from_secs(900))
        .unwrap();
    let edges = q.parse(&fixture("service_map.json")).unwrap();
    assert_eq!(edges.len(), 3);
    assert_eq!(
        (edges[0].caller.as_str(), edges[0].callee.as_str()),
        ("gateway", "chat-api")
    );
    assert_eq!(
        (edges[0].calls, edges[0].errors, edges[0].p95_ms),
        (54_000, 120, Some(51.2))
    );
}

#[test]
fn flattened_span_attributes_are_gathered() {
    let mut result = fixture("trace.json");
    let i = result.column_index("span_attributes").unwrap();
    result.columns[i].name = "span_attributes.http.route".into();
    result.columns[i].data_type = "String".into();
    for (n, row) in result.rows.iter_mut().enumerate() {
        row[i] = if n == 0 {
            serde_json::json!("POST /v1/messages")
        } else {
            serde_json::Value::Null
        };
    }
    let q = Queries::default()
        .trace("5b8efff798038103d269b633813fc60c")
        .unwrap();
    let trace = q.parse(&result).unwrap().unwrap();
    assert_eq!(
        trace.spans[0].attributes,
        serde_json::json!({ "http.route": "POST /v1/messages" })
    );
    assert_eq!(trace.spans[1].attributes, serde_json::json!({}));
}

#[test]
fn trace_parses_into_a_waterfall() {
    let q = Queries::default()
        .trace("5b8efff798038103d269b633813fc60c")
        .unwrap();
    let trace = q.parse(&fixture("trace.json")).unwrap().unwrap();
    assert_eq!(trace.trace_id, "5b8efff798038103d269b633813fc60c");
    assert_eq!(trace.start, at_nanos(1_765_324_800_000_000_000));
    assert_eq!(trace.duration_ms, 42.0);
    assert_eq!(trace.services, ["chat-api", "gateway"]);
    let shape: Vec<(&str, usize, f64)> = trace
        .spans
        .iter()
        .map(|s| (s.name.as_str(), s.depth, s.offset_ms))
        .collect();
    assert_eq!(
        shape,
        [
            ("POST /v1/messages", 0, 0.0),
            ("chat-api send", 1, 1.0),
            ("SendMessage", 2, 2.5),
            ("INSERT messages", 3, 3.0)
        ]
    );
    let root = &trace.spans[0];
    assert_eq!(root.parent_span_id, None);
    assert_eq!(root.status, SpanStatus::Error);
    assert_eq!(root.status_message.as_deref(), Some("upstream failed"));
    assert_eq!(root.attributes["http.response.status_code"], 502);
    assert_eq!(trace.spans[1].attributes, serde_json::json!({}));
    assert_eq!(trace.spans[2].attributes["rpc.system"], "grpc");
    assert_eq!(trace.spans[3].status, SpanStatus::Ok);
    assert_eq!(trace.spans[2].duration_ms, 37.5);
    let empty = QueryResult {
        columns: fixture("trace.json").columns,
        ..QueryResult::default()
    };
    assert!(q.parse(&empty).unwrap().is_none());
}

#[test]
fn slow_traces_and_errors_parse() {
    let q = Queries::default()
        .slow_traces(Some("chat-api"), Duration::from_secs(3600), 20)
        .unwrap();
    let slow = q.parse(&fixture("slow_traces.json")).unwrap();
    assert_eq!(slow.len(), 2);
    assert_eq!(slow[0].duration_ms, 2350.0);
    assert_eq!(slow[0].service.as_deref(), Some("chat-api"));
    assert_eq!(slow[0].status, SpanStatus::Error);
    assert_eq!(slow[1].start, at_nanos(1_765_324_740_000_000_000));
    let q = Queries::default()
        .errors(Duration::from_secs(3600), None)
        .unwrap();
    let errors = q.parse(&fixture("errors.json")).unwrap();
    assert_eq!(errors[0].occurrences, 57);
    assert_eq!(errors[0].message.as_deref(), Some("deadline exceeded"));
    assert_eq!(errors[0].last_seen, at_nanos(1_765_324_800_002_500_000));
    assert_eq!(errors[1].message, None);
    assert_eq!(errors[1].operation, "POST /v1/messages");
}

#[test]
fn log_search_parses_raw_and_masked_rows() {
    let q = Queries::default()
        .log_search(
            "timeout",
            &LogFilters::default(),
            OffsetDateTime::UNIX_EPOCH,
            50,
        )
        .unwrap();
    let logs = q.parse(&fixture("log_search.json")).unwrap();
    assert_eq!(logs.len(), 2);
    assert!(!logs[0].masked);
    assert_eq!(logs[0].ts, at_nanos(1_765_324_800_123_000_000));
    assert_eq!(logs[0].level.as_deref(), Some("l1"));
    assert_eq!(
        logs[0].trace_id.as_deref(),
        Some("0af7651916cd43dd8448eb211c80319c")
    );
    assert!(logs[1].masked);
    assert_eq!(logs[1].lines, 2);
    assert_eq!(logs[1].level, None);
    assert_eq!(logs[1].message.lines().count(), 2);
    assert_eq!(
        celliary_obs::mask(&logs[0].message),
        "db pool timeout for account_id=<account> from <ip>"
    );
}

#[test]
fn node_series_parses() {
    let server = "mad-a-1".parse().unwrap();
    let q = Queries::default()
        .node_series(
            &server,
            NodeMetric::CpuPercent,
            Duration::from_secs(3600),
            Duration::from_secs(60),
        )
        .unwrap();
    let points = q.parse(&fixture("node_series.json")).unwrap();
    assert_eq!(points.len(), 3);
    assert_eq!(points[0].ts, at_nanos(1_765_324_800_000_000_000));
    assert_eq!(points[0].value, Some(12.5));
    assert_eq!(points[1].value, None);
}

#[test]
fn parse_errors_name_the_column() {
    let q = Queries::default()
        .services_red(Duration::from_secs(60))
        .unwrap();
    let err = q.parse(&fixture("sql_select.json")).unwrap_err();
    assert_eq!(err.column, "requests");
}

#[test]
fn promql_matrix_parses() {
    let series = PromSeries::from_response(include_str!("fixtures/promql_matrix.json")).unwrap();
    assert_eq!(series.len(), 2);
    assert_eq!(series[0].labels["server"], "mad-a-1");
    assert_eq!(series[0].points[0], (1_765_324_800_000, 12.5));
    assert_eq!(series[0].points[1], (1_765_324_860_500, 13.0));
    assert!(series[0].points[2].1.is_nan());
    assert_eq!(series[1].points[0].1, f64::INFINITY);
    match PromSeries::from_response(include_str!("fixtures/promql_error.json")) {
        Err(Error::Status { message, .. }) => assert!(message.contains("parse error")),
        other => panic!("{other:?}"),
    }
}
