use crate::line::Line;
use crate::schema::{
    CONTAINER_TABLE, ContainerMetric, EVENT_TABLE, LOG_TABLE, NODE_TABLE, NodeMetric, PROBE_TABLE,
};
use celliary_core::{AppId, CellId, LevelId, ServerId, SiteId};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Fatal,
}

impl Severity {
    pub const ALL: [Self; 6] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warn,
        Self::Error,
        Self::Fatal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trace => "trace",
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
            Self::Fatal => "fatal",
        }
    }

    pub fn and_above(self) -> impl Iterator<Item = Self> {
        Self::ALL.into_iter().filter(move |s| *s >= self)
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Severity {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "trace" => Ok(Self::Trace),
            "debug" => Ok(Self::Debug),
            "info" | "notice" => Ok(Self::Info),
            "warn" | "warning" => Ok(Self::Warn),
            "error" | "err" => Ok(Self::Error),
            "fatal" | "crit" | "critical" | "alert" | "emerg" => Ok(Self::Fatal),
            _ => Err(format!("unknown severity {s:?}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeSample {
    pub cell: CellId,
    pub site: SiteId,
    pub server: ServerId,
    pub ts_ms: i64,
    pub cpu_percent: f64,
    pub memory_used_bytes: f64,
    pub memory_total_bytes: f64,
    pub disk_used_bytes: f64,
    pub disk_total_bytes: f64,
    pub net_in_bytes_per_sec: f64,
    pub net_out_bytes_per_sec: f64,
    pub load1: f64,
}

impl NodeSample {
    pub fn value(&self, metric: NodeMetric) -> f64 {
        match metric {
            NodeMetric::CpuPercent => self.cpu_percent,
            NodeMetric::MemoryUsedBytes => self.memory_used_bytes,
            NodeMetric::MemoryTotalBytes => self.memory_total_bytes,
            NodeMetric::DiskUsedBytes => self.disk_used_bytes,
            NodeMetric::DiskTotalBytes => self.disk_total_bytes,
            NodeMetric::NetInBytesPerSec => self.net_in_bytes_per_sec,
            NodeMetric::NetOutBytesPerSec => self.net_out_bytes_per_sec,
            NodeMetric::Load1 => self.load1,
        }
    }

    pub fn to_line(&self) -> Line {
        let line = Line::new(NODE_TABLE, self.ts_ms)
            .tag("cell", self.cell.as_str())
            .tag("site", self.site.as_str())
            .tag("server", self.server.as_str());
        NodeMetric::ALL
            .into_iter()
            .fold(line, |line, m| line.field(m.column(), self.value(m)))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContainerSample {
    pub cell: CellId,
    pub server: ServerId,
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub instance: String,
    pub ts_ms: i64,
    pub cpu_percent: f64,
    pub memory_used_bytes: f64,
    pub memory_limit_bytes: f64,
    pub net_in_bytes_per_sec: f64,
    pub net_out_bytes_per_sec: f64,
}

impl ContainerSample {
    pub fn value(&self, metric: ContainerMetric) -> f64 {
        match metric {
            ContainerMetric::CpuPercent => self.cpu_percent,
            ContainerMetric::MemoryUsedBytes => self.memory_used_bytes,
            ContainerMetric::MemoryLimitBytes => self.memory_limit_bytes,
            ContainerMetric::NetInBytesPerSec => self.net_in_bytes_per_sec,
            ContainerMetric::NetOutBytesPerSec => self.net_out_bytes_per_sec,
        }
    }

    pub fn to_line(&self) -> Line {
        let line = Line::new(CONTAINER_TABLE, self.ts_ms)
            .tag("cell", self.cell.as_str())
            .tag("server", self.server.as_str())
            .tag("level", self.level.as_str())
            .tag("app", self.app.as_str())
            .tag("component", self.component.as_str())
            .tag("instance", self.instance.as_str());
        ContainerMetric::ALL
            .into_iter()
            .fold(line, |line, m| line.field(m.column(), self.value(m)))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeSample {
    pub from_cell: CellId,
    pub from_server: ServerId,
    pub to_cell: CellId,
    pub to_server: ServerId,
    pub rtt_ms: Option<f64>,
    pub ts_ms: i64,
}

impl ProbeSample {
    pub fn to_line(&self) -> Line {
        Line::new(PROBE_TABLE, self.ts_ms)
            .tag("from_cell", self.from_cell.as_str())
            .tag("to_cell", self.to_cell.as_str())
            .tag("from_server", self.from_server.as_str())
            .tag("to_server", self.to_server.as_str())
            .field_opt("rtt_ms", self.rtt_ms)
            .field("lost", self.rtt_ms.is_none())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRecord {
    pub cell: CellId,
    pub server: ServerId,
    pub level: Option<LevelId>,
    pub app: Option<AppId>,
    pub component: String,
    pub severity: Severity,
    pub message: String,
    pub trace_id: Option<String>,
    pub ts_ms: i64,
}

impl LogRecord {
    pub fn to_line(&self) -> Line {
        Line::new(LOG_TABLE, self.ts_ms)
            .tag("cell", self.cell.as_str())
            .tag("server", self.server.as_str())
            .tag_opt("level", self.level.as_ref().map(LevelId::as_str))
            .tag_opt("app", self.app.as_ref().map(AppId::as_str))
            .tag("component", self.component.as_str())
            .tag("severity", self.severity.as_str())
            .field("message", self.message.as_str())
            .field_opt("trace_id", self.trace_id.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    pub cell: CellId,
    pub kind: String,
    pub severity: Severity,
    pub name: String,
    pub state: Option<String>,
    pub server: Option<ServerId>,
    pub app: Option<AppId>,
    pub message: String,
    pub entry: Option<String>,
    pub ts_ms: i64,
}

impl EventRecord {
    pub fn to_line(&self) -> Line {
        Line::new(EVENT_TABLE, self.ts_ms)
            .tag("cell", self.cell.as_str())
            .tag("kind", self.kind.as_str())
            .tag("severity", self.severity.as_str())
            .field("name", self.name.as_str())
            .field_opt("state", self.state.as_deref())
            .field_opt("server", self.server.as_ref().map(ServerId::as_str))
            .field_opt("app", self.app.as_ref().map(AppId::as_str))
            .field("message", self.message.as_str())
            .field_opt("entry", self.entry.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::line::FieldValue;
    use crate::schema::schema_statements;

    fn id<T: FromStr>(s: &str) -> T
    where
        T::Err: fmt::Debug,
    {
        s.parse().unwrap()
    }

    fn ddl(table: &str) -> String {
        schema_statements()
            .into_iter()
            .find(|s| s.starts_with(&format!("CREATE TABLE IF NOT EXISTS {table} (")))
            .unwrap()
            .replace('"', "")
    }

    fn assert_matches_ddl(line: &Line) {
        let ddl = ddl(&line.measurement);
        for tag in line.tags.keys() {
            assert!(
                ddl.contains(&format!("  {tag} STRING,")),
                "tag {tag} in {ddl}"
            );
        }
        for (field, value) in &line.fields {
            let kind = match value {
                FieldValue::F64(_) => "DOUBLE",
                FieldValue::I64(_) => "BIGINT",
                FieldValue::U64(_) => "BIGINT UNSIGNED",
                FieldValue::Bool(_) => "BOOLEAN",
                FieldValue::Str(_) => "STRING",
            };
            assert!(
                ddl.contains(&format!("  {field} {kind}")),
                "field {field} {kind} in {ddl}"
            );
        }
    }

    #[test]
    fn samples_match_their_tables() {
        let node = NodeSample {
            cell: id("madrid"),
            site: id("mad-a"),
            server: id("mad-a-1"),
            ts_ms: 1_765_324_800_000,
            cpu_percent: 12.5,
            memory_used_bytes: 4e9,
            memory_total_bytes: 16e9,
            disk_used_bytes: 1e11,
            disk_total_bytes: 5e11,
            net_in_bytes_per_sec: 1200.0,
            net_out_bytes_per_sec: 800.0,
            load1: 0.7,
        };
        let container = ContainerSample {
            cell: id("madrid"),
            server: id("mad-a-1"),
            level: id("l1"),
            app: id("chat"),
            component: "api".into(),
            instance: "api-7f3c".into(),
            ts_ms: 1,
            cpu_percent: 3.0,
            memory_used_bytes: 1e8,
            memory_limit_bytes: 5e8,
            net_in_bytes_per_sec: 10.0,
            net_out_bytes_per_sec: 20.0,
        };
        let probe = ProbeSample {
            from_cell: id("madrid"),
            from_server: id("mad-a-1"),
            to_cell: id("paris"),
            to_server: id("par-a-1"),
            rtt_ms: Some(18.2),
            ts_ms: 1,
        };
        let log = LogRecord {
            cell: id("madrid"),
            server: id("mad-a-1"),
            level: Some(id("l1")),
            app: Some(id("chat")),
            component: "api".into(),
            severity: Severity::Error,
            message: "boom".into(),
            trace_id: Some("0af7651916cd43dd8448eb211c80319c".into()),
            ts_ms: 1,
        };
        let event = EventRecord {
            cell: id("madrid"),
            kind: "alert".into(),
            severity: Severity::Warn,
            name: "disk_full".into(),
            state: Some("firing".into()),
            server: Some(id("mad-a-1")),
            app: None,
            message: "disk 91% full".into(),
            entry: Some("e-1".into()),
            ts_ms: 1,
        };
        for line in [
            node.to_line(),
            container.to_line(),
            probe.to_line(),
            log.to_line(),
            event.to_line(),
        ] {
            assert_matches_ddl(&line);
            line.to_line_protocol().unwrap();
        }
        assert_eq!(
            node.to_line().to_line_protocol().unwrap(),
            "celliary_node,cell=madrid,server=mad-a-1,site=mad-a cpu_percent=12.5,disk_total_bytes=500000000000.0,disk_used_bytes=100000000000.0,load1=0.7,memory_total_bytes=16000000000.0,memory_used_bytes=4000000000.0,net_in_bytes_per_sec=1200.0,net_out_bytes_per_sec=800.0 1765324800000"
        );
    }

    #[test]
    fn lost_probes_have_no_rtt() {
        let probe = ProbeSample {
            from_cell: id("madrid"),
            from_server: id("mad-a-1"),
            to_cell: id("paris"),
            to_server: id("par-a-1"),
            rtt_ms: None,
            ts_ms: 9,
        };
        assert_eq!(
            probe.to_line().to_line_protocol().unwrap(),
            "celliary_probe,from_cell=madrid,from_server=mad-a-1,to_cell=paris,to_server=par-a-1 lost=true 9"
        );
    }

    #[test]
    fn severities_parse_and_order() {
        assert_eq!("WARNING".parse::<Severity>().unwrap(), Severity::Warn);
        assert_eq!("crit".parse::<Severity>().unwrap(), Severity::Fatal);
        assert!("loud".parse::<Severity>().is_err());
        let above: Vec<Severity> = Severity::Warn.and_above().collect();
        assert_eq!(above, [Severity::Warn, Severity::Error, Severity::Fatal]);
    }
}
