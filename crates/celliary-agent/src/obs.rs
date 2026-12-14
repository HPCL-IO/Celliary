use crate::node::Telemetry;
use async_trait::async_trait;
use celliary_core::*;
use celliary_obs::{
    ContainerSample, GreptimeClient, Line, LogFilters, LogRecord, NodeMetric, NodeSample,
    ProbeSample, Queries, Severity,
};
use celliary_panel::ObsError;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct GreptimeTelemetry {
    pub client: GreptimeClient,
    schema_ready: AtomicBool,
}

impl GreptimeTelemetry {
    pub fn new(client: GreptimeClient) -> Self {
        Self {
            client,
            schema_ready: AtomicBool::new(false),
        }
    }

    pub async fn initialize(&self, queries: &Queries) -> Result<bool, String> {
        self.client
            .ensure_database()
            .await
            .map_err(|e| e.to_string())?;
        let report = self
            .client
            .apply_schema(queries)
            .await
            .map_err(|e| e.to_string())?;
        self.schema_ready.store(true, Ordering::Release);
        Ok(report.traces)
    }

    pub fn ready(&self) -> bool {
        self.schema_ready.load(Ordering::Acquire)
    }
}

const MB: f64 = 1024.0 * 1024.0;
const GB: f64 = 1024.0 * MB;

pub fn lines(report: &ServerReport, state: &CombState) -> Vec<Line> {
    let ts = report.at_ms as i64;
    let info = state.servers.get(&report.server);
    let memory_total = info.map(|s| s.memory_mb as f64 * MB).unwrap_or(0.0);
    let disk_total = info.map(|s| s.disk_gb as f64 * GB).unwrap_or(0.0);
    let mut out = vec![
        NodeSample {
            cell: report.cell.clone(),
            site: info
                .map(|s| s.site.clone())
                .unwrap_or_else(|| SiteId::new("unknown").expect("valid id")),
            server: report.server.clone(),
            ts_ms: ts,
            cpu_percent: report.observation.cpu_percent as f64,
            memory_used_bytes: memory_total * report.observation.memory_percent as f64 / 100.0,
            memory_total_bytes: memory_total,
            disk_used_bytes: disk_total * report.observation.disk_percent as f64 / 100.0,
            disk_total_bytes: disk_total,
            net_in_bytes_per_sec: report.net_in_bps as f64 / 8.0,
            net_out_bytes_per_sec: report.net_out_bps as f64 / 8.0,
            load1: 0.0,
        }
        .to_line(),
    ];
    for i in &report.instances {
        out.push(
            ContainerSample {
                cell: report.cell.clone(),
                server: report.server.clone(),
                level: i.level.clone(),
                app: i.app.clone(),
                component: i.component.clone(),
                instance: i.instance.clone(),
                ts_ms: ts,
                cpu_percent: i.cpu_percent as f64,
                memory_used_bytes: i.memory_mb as f64 * MB,
                memory_limit_bytes: 0.0,
                net_in_bytes_per_sec: 0.0,
                net_out_bytes_per_sec: 0.0,
            }
            .to_line(),
        );
    }
    for (to, rtt) in &report.rtt_ms {
        let to_cell = state
            .servers
            .get(to)
            .map(|s| s.cell.clone())
            .unwrap_or_else(|| report.cell.clone());
        out.push(
            ProbeSample {
                from_cell: report.cell.clone(),
                from_server: report.server.clone(),
                to_cell,
                to_server: to.clone(),
                rtt_ms: Some(*rtt),
                ts_ms: ts,
            }
            .to_line(),
        );
    }
    for e in &report.errors {
        out.push(
            LogRecord {
                cell: report.cell.clone(),
                server: report.server.clone(),
                level: None,
                app: None,
                component: "celliary-agent".into(),
                severity: Severity::Error,
                message: e.clone(),
                trace_id: None,
                ts_ms: ts,
            }
            .to_line(),
        );
    }
    out
}

#[async_trait]
impl Telemetry for GreptimeTelemetry {
    async fn push(&self, report: &ServerReport, state: &CombState) -> Result<(), String> {
        if !self.ready() {
            return Err("waiting for the GreptimeDB schema".into());
        }
        self.client
            .write_lines(&lines(report, state))
            .await
            .map_err(|e| e.to_string())
    }
}

pub struct GreptimeObservability {
    pub client: GreptimeClient,
    pub queries: Queries,
}

fn window(
    params: &BTreeMap<String, String>,
    key: &str,
    default: Duration,
) -> Result<Duration, String> {
    match params.get(key) {
        Some(v) => celliary_manifest::parse_duration(v)
            .ok_or_else(|| format!("{key} must look like 15m, 1h or 7d")),
        None => Ok(default),
    }
}

fn number(params: &BTreeMap<String, String>, key: &str, default: u32) -> Result<u32, String> {
    params
        .get(key)
        .map(|v| {
            v.parse::<u32>()
                .map_err(|_| format!("{key} must be a number"))
        })
        .unwrap_or(Ok(default))
        .map(|n| n.clamp(1, 1000))
}

fn id<T: std::str::FromStr>(
    params: &BTreeMap<String, String>,
    key: &str,
) -> Result<Option<T>, String> {
    params
        .get(key)
        .filter(|v| !v.is_empty())
        .map(|v| {
            v.parse::<T>()
                .map_err(|_| format!("{key} is not a valid id"))
        })
        .transpose()
}

fn metric(name: &str) -> Result<NodeMetric, String> {
    Ok(match name {
        "cpu" => NodeMetric::CpuPercent,
        "memory" => NodeMetric::MemoryUsedBytes,
        "disk" => NodeMetric::DiskUsedBytes,
        "net_in" => NodeMetric::NetInBytesPerSec,
        "net_out" => NodeMetric::NetOutBytesPerSec,
        "load" => NodeMetric::Load1,
        other => return Err(format!("unknown metric {other:?}")),
    })
}

const TABLE_NOT_FOUND: i64 = 4001;

fn upstream(e: celliary_obs::Error) -> ObsError {
    match e {
        celliary_obs::Error::Invalid(e) => ObsError::BadRequest(e.to_string()),
        other => ObsError::Upstream(other.to_string()),
    }
}

fn to<T>(v: Result<T, celliary_obs::Error>) -> Result<T, ObsError> {
    v.map_err(upstream)
}

fn or_empty<T: Default>(v: Result<T, celliary_obs::Error>) -> Result<T, ObsError> {
    match v {
        Err(celliary_obs::Error::Status {
            code: Some(TABLE_NOT_FOUND),
            ..
        }) => Ok(T::default()),
        other => to(other),
    }
}

impl GreptimeObservability {
    async fn answer(&self, what: &str, p: &BTreeMap<String, String>) -> Result<Value, ObsError> {
        let w = |d| window(p, "window", d);
        let rows = |v: Value| json!({ "rows": v });
        Ok(match what {
            "services" => {
                let q = self
                    .queries
                    .services_red(w(Duration::from_secs(900))?)
                    .map_err(|e| ObsError::BadRequest(e.to_string()))?;
                rows(json!(or_empty(self.client.run(&q).await)?))
            }
            "map" => {
                let q = self
                    .queries
                    .service_map(w(Duration::from_secs(900))?)
                    .map_err(|e| ObsError::BadRequest(e.to_string()))?;
                rows(json!(or_empty(self.client.run(&q).await)?))
            }
            "trace" => {
                let tid = p.get("trace_id").ok_or("trace_id is missing")?;
                let q = self
                    .queries
                    .trace(tid)
                    .map_err(|e| ObsError::BadRequest(e.to_string()))?;
                json!({ "trace": or_empty(self.client.run(&q).await)? })
            }
            "slow" => {
                let q = self
                    .queries
                    .slow_traces(
                        p.get("service").map(String::as_str),
                        w(Duration::from_secs(3600))?,
                        number(p, "limit", 20)?,
                    )
                    .map_err(|e| ObsError::BadRequest(e.to_string()))?;
                rows(json!(or_empty(self.client.run(&q).await)?))
            }
            "errors" => {
                let q = self
                    .queries
                    .errors(
                        w(Duration::from_secs(3600))?,
                        p.get("service").map(String::as_str),
                    )
                    .map_err(|e| ObsError::BadRequest(e.to_string()))?;
                rows(json!(or_empty(self.client.run(&q).await)?))
            }
            "logs" => {
                let filters = LogFilters {
                    cell: id(p, "cell")?,
                    server: id(p, "server")?,
                    level: id(p, "level")?,
                    app: id(p, "app")?,
                    min_severity: p
                        .get("severity")
                        .map(|s| s.parse::<Severity>())
                        .transpose()?,
                };
                let since = time::OffsetDateTime::now_utc()
                    - window(p, "since", Duration::from_secs(3600))?;
                let q = self
                    .queries
                    .log_search(
                        p.get("q").map(String::as_str).unwrap_or(""),
                        &filters,
                        since,
                        number(p, "limit", 200)?,
                    )
                    .map_err(|e| ObsError::BadRequest(e.to_string()))?;
                rows(json!(to(self.client.run(&q).await)?))
            }
            "node" => {
                let server: ServerId = id(p, "server")?.ok_or("server is missing")?;
                let m = metric(p.get("metric").map(String::as_str).unwrap_or("cpu"))?;
                let q = self
                    .queries
                    .node_series(
                        &server,
                        m,
                        w(Duration::from_secs(3600))?,
                        window(p, "step", Duration::from_secs(60))?,
                    )
                    .map_err(|e| ObsError::BadRequest(e.to_string()))?;
                rows(json!(to(self.client.run(&q).await)?))
            }
            other => return Err(ObsError::BadRequest(format!("unknown view {other:?}"))),
        })
    }
}

#[async_trait]
impl celliary_panel::Observability for GreptimeObservability {
    async fn query(
        &self,
        what: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<Value, ObsError> {
        self.answer(what, params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;

    #[tokio::test]
    async fn reports_cannot_implicitly_create_unmanaged_tables() {
        let mut f = Fixture::new("acme");
        let servers = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        let r = ServerReport::empty(servers[0].clone(), CellId::new("madrid").unwrap(), 1_000);
        let client = GreptimeClient::new("http://127.0.0.1:1", "celliary", None).unwrap();
        let sink = GreptimeTelemetry::new(client);
        let err = sink.push(&r, &f.state()).await.unwrap_err();
        assert!(err.contains("waiting for the GreptimeDB schema"));
    }

    #[test]
    fn a_report_becomes_node_container_probe_and_log_lines() {
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        let state = f.state();
        let mut r = ServerReport::empty(mad[0].clone(), CellId::new("madrid").unwrap(), 1_000);
        r.rtt_ms.insert(mad[1].clone(), 0.4);
        r.errors.push("cannot start x".into());
        r.instances.push(InstanceReport {
            level: LevelId::new("prod").unwrap(),
            app: AppId::new("shop").unwrap(),
            component: "web".into(),
            instance: "s0-a".into(),
            version: "1".into(),
            port: 20000,
            healthy: true,
            active: true,
            cpu_percent: 3.0,
            memory_mb: 100,
            requests_per_s: 0.0,
            errors_per_s: 0.0,
            p95_ms: 0.0,
        });
        let l = lines(&r, &state);
        assert_eq!(l.len(), 4);
        assert!(metric("cpu").is_ok() && metric("nope").is_err());
        let p = BTreeMap::from([("window".to_string(), "2h".to_string())]);
        assert_eq!(
            window(&p, "window", Duration::ZERO).unwrap(),
            Duration::from_secs(7200)
        );
        assert!(
            number(
                &BTreeMap::from([("limit".to_string(), "x".to_string())]),
                "limit",
                1
            )
            .is_err()
        );
    }
}
