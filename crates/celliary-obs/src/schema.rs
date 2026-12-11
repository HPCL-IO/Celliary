use crate::mask::mask_sql;
use serde::{Deserialize, Serialize};

pub const TIME_COLUMN: &str = "greptime_timestamp";
pub const NODE_TABLE: &str = "celliary_node";
pub const CONTAINER_TABLE: &str = "celliary_container";
pub const PROBE_TABLE: &str = "celliary_probe";
pub const LOG_TABLE: &str = "celliary_logs";
pub const MASKED_LOG_TABLE: &str = "celliary_logs_masked";
pub const EVENT_TABLE: &str = "celliary_events";
pub const NODE_ROLLUP_TABLE: &str = "celliary_node_5m";
pub const CONTAINER_ROLLUP_TABLE: &str = "celliary_container_5m";
pub const PROBE_ROLLUP_TABLE: &str = "celliary_probe_5m";
pub const SPAN_RED_TABLE: &str = "celliary_span_red_1m";
pub const TRACE_TABLE: &str = "opentelemetry_traces";
pub const TRACE_PIPELINE: &str = "greptime_trace_v2";
pub const RAW_TTL: &str = "30d";
pub const RAW_LOG_TTL: &str = "7d";
pub const ROLLUP_TTL: &str = "365d";
pub const ROLLUP_SECS: u64 = 300;
pub const MASK_AFTER_SECS: u64 = 7 * 86_400;
pub const SKETCH: &str = "1024, 0.01";
pub const FLOWS: [&str; 5] = [
    "celliary_node_rollup",
    "celliary_container_rollup",
    "celliary_probe_rollup",
    "celliary_logs_mask",
    "celliary_span_red",
];

pub(crate) const NODE_TAGS: [&str; 3] = ["cell", "site", "server"];
pub(crate) const CONTAINER_TAGS: [&str; 6] =
    ["cell", "server", "level", "app", "component", "instance"];
pub(crate) const PROBE_TAGS: [&str; 4] = ["from_cell", "to_cell", "from_server", "to_server"];
pub(crate) const LOG_TAGS: [&str; 6] = ["cell", "server", "level", "app", "component", "severity"];
pub(crate) const EVENT_TAGS: [&str; 3] = ["cell", "kind", "severity"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeMetric {
    CpuPercent,
    MemoryUsedBytes,
    MemoryTotalBytes,
    DiskUsedBytes,
    DiskTotalBytes,
    NetInBytesPerSec,
    NetOutBytesPerSec,
    Load1,
}

impl NodeMetric {
    pub const ALL: [Self; 8] = [
        Self::CpuPercent,
        Self::MemoryUsedBytes,
        Self::MemoryTotalBytes,
        Self::DiskUsedBytes,
        Self::DiskTotalBytes,
        Self::NetInBytesPerSec,
        Self::NetOutBytesPerSec,
        Self::Load1,
    ];

    pub fn column(self) -> &'static str {
        match self {
            Self::CpuPercent => "cpu_percent",
            Self::MemoryUsedBytes => "memory_used_bytes",
            Self::MemoryTotalBytes => "memory_total_bytes",
            Self::DiskUsedBytes => "disk_used_bytes",
            Self::DiskTotalBytes => "disk_total_bytes",
            Self::NetInBytesPerSec => "net_in_bytes_per_sec",
            Self::NetOutBytesPerSec => "net_out_bytes_per_sec",
            Self::Load1 => "load1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContainerMetric {
    CpuPercent,
    MemoryUsedBytes,
    MemoryLimitBytes,
    NetInBytesPerSec,
    NetOutBytesPerSec,
}

impl ContainerMetric {
    pub const ALL: [Self; 5] = [
        Self::CpuPercent,
        Self::MemoryUsedBytes,
        Self::MemoryLimitBytes,
        Self::NetInBytesPerSec,
        Self::NetOutBytesPerSec,
    ];

    pub fn column(self) -> &'static str {
        match self {
            Self::CpuPercent => "cpu_percent",
            Self::MemoryUsedBytes => "memory_used_bytes",
            Self::MemoryLimitBytes => "memory_limit_bytes",
            Self::NetInBytesPerSec => "net_in_bytes_per_sec",
            Self::NetOutBytesPerSec => "net_out_bytes_per_sec",
        }
    }
}

pub fn schema_statements() -> Vec<String> {
    let node: Vec<&str> = NodeMetric::ALL.iter().map(|m| m.column()).collect();
    let container: Vec<&str> = ContainerMetric::ALL.iter().map(|m| m.column()).collect();
    vec![
        metric_table(NODE_TABLE, &NODE_TAGS, &node),
        metric_table(CONTAINER_TABLE, &CONTAINER_TAGS, &container),
        table(
            PROBE_TABLE,
            &PROBE_TAGS,
            &["rtt_ms DOUBLE", "lost BOOLEAN"],
            TIME_COLUMN,
            &format!("ttl = '{RAW_TTL}'"),
        ),
        table(
            LOG_TABLE,
            &LOG_TAGS,
            &[
                &format!("message STRING {FULLTEXT}"),
                &format!("trace_id STRING {SKIPPING}"),
            ],
            TIME_COLUMN,
            &format!("ttl = '{RAW_LOG_TTL}', 'append_mode' = 'true'"),
        ),
        table(
            MASKED_LOG_TABLE,
            &LOG_TAGS,
            &[
                &format!("message STRING {FULLTEXT}"),
                &format!("trace_id STRING {SKIPPING}"),
                "lines BIGINT",
            ],
            "time_window",
            &format!("ttl = '{RAW_TTL}'"),
        ),
        table(
            EVENT_TABLE,
            &EVENT_TAGS,
            &[
                "name STRING",
                "state STRING",
                "server STRING",
                "app STRING",
                &format!("message STRING {FULLTEXT}"),
                "entry STRING",
            ],
            TIME_COLUMN,
            &format!("ttl = '{RAW_TTL}', 'append_mode' = 'true'"),
        ),
        metric_rollup_table(NODE_ROLLUP_TABLE, &NODE_TAGS, &node),
        metric_rollup_table(CONTAINER_ROLLUP_TABLE, &CONTAINER_TAGS, &container),
        table(
            PROBE_ROLLUP_TABLE,
            &PROBE_TAGS,
            &[
                "rtt_ms_avg DOUBLE",
                "rtt_ms_max DOUBLE",
                "probes BIGINT",
                "lost BIGINT",
            ],
            "time_window",
            &format!("ttl = '{ROLLUP_TTL}'"),
        ),
        metric_rollup_flow(FLOWS[0], NODE_TABLE, NODE_ROLLUP_TABLE, &NODE_TAGS, &node),
        metric_rollup_flow(
            FLOWS[1],
            CONTAINER_TABLE,
            CONTAINER_ROLLUP_TABLE,
            &CONTAINER_TAGS,
            &container,
        ),
        Flow {
            name: FLOWS[2],
            source: PROBE_TABLE,
            sink: PROBE_ROLLUP_TABLE,
            every: "5m",
            comment: "Five-minute probe round trips, kept one year",
            keys: &PROBE_TAGS,
            outputs: &[
                "avg(rtt_ms) AS rtt_ms_avg",
                "max(rtt_ms) AS rtt_ms_max",
                "count(*) AS probes",
                "sum(CASE WHEN lost THEN 1 ELSE 0 END) AS lost",
            ],
            window: &format!("date_bin('5 minutes'::INTERVAL, {TIME_COLUMN})"),
        }
        .sql(),
        Flow {
            name: FLOWS[3],
            source: LOG_TABLE,
            sink: MASKED_LOG_TABLE,
            every: "1m",
            comment: "Log copy with user IP addresses and account ids masked, kept 30 days",
            keys: &LOG_TAGS,
            outputs: &[
                &format!(
                    "CAST(string_agg({}, chr(10)) AS STRING) AS message",
                    mask_sql("message")
                ),
                "max(trace_id) AS trace_id",
                "count(*) AS lines",
            ],
            window: &format!("date_bin('1 millisecond'::INTERVAL, {TIME_COLUMN})"),
        }
        .sql(),
    ]
}

pub(crate) fn trace_schema_statements(traces: &str) -> Vec<String> {
    vec![
        table(
            SPAN_RED_TABLE,
            &["service_name", "span_kind"],
            &["requests BIGINT", "errors BIGINT", "latency_sketch BINARY"],
            "time_window",
            &format!("ttl = '{RAW_TTL}'"),
        ),
        Flow {
            name: FLOWS[4],
            source: traces,
            sink: SPAN_RED_TABLE,
            every: "1m",
            comment: "Requests, errors and a latency sketch per service and span kind per minute",
            keys: &["service_name", "span_kind"],
            outputs: &[
                "count(*) AS requests",
                "sum(CASE WHEN span_status_code = 'STATUS_CODE_ERROR' THEN 1 ELSE 0 END) AS errors",
                &format!("uddsketch_state({SKETCH}, CAST(duration_nano AS DOUBLE) / 1000000.0) AS latency_sketch"),
            ],
            window: "date_bin('1 minutes'::INTERVAL, \"timestamp\")",
        }
        .sql(),
    ]
}

const FULLTEXT: &str =
    "FULLTEXT INDEX WITH (backend = 'bloom', analyzer = 'English', case_sensitive = 'false')";
const SKIPPING: &str =
    "SKIPPING INDEX WITH (type = 'BLOOM', granularity = 10240, false_positive_rate = 0.01)";

fn quoted(column: &str) -> String {
    match column.split_once(' ') {
        Some((name, rest)) => format!("\"{name}\" {rest}"),
        None => format!("\"{column}\""),
    }
}

fn table(name: &str, tags: &[&str], fields: &[&str], time: &str, options: &str) -> String {
    let keys: Vec<String> = tags.iter().map(|t| quoted(t)).collect();
    let columns: Vec<String> = tags
        .iter()
        .map(|t| quoted(&format!("{t} STRING")))
        .chain(fields.iter().map(|f| quoted(f)))
        .chain([
            quoted(&format!("{time} TIMESTAMP(9) TIME INDEX")),
            format!("PRIMARY KEY ({})", keys.join(", ")),
        ])
        .collect();
    format!(
        "CREATE TABLE IF NOT EXISTS {name} (\n  {}\n) WITH ({options})",
        columns.join(",\n  ")
    )
}

fn metric_table(name: &str, tags: &[&str], metrics: &[&str]) -> String {
    let fields: Vec<String> = metrics.iter().map(|m| format!("{m} DOUBLE")).collect();
    let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
    table(
        name,
        tags,
        &fields,
        TIME_COLUMN,
        &format!("ttl = '{RAW_TTL}'"),
    )
}

fn metric_rollup_table(name: &str, tags: &[&str], metrics: &[&str]) -> String {
    let fields: Vec<String> = metrics
        .iter()
        .flat_map(|m| [format!("{m}_avg DOUBLE"), format!("{m}_max DOUBLE")])
        .chain(["samples BIGINT".to_owned()])
        .collect();
    let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
    table(
        name,
        tags,
        &fields,
        "time_window",
        &format!("ttl = '{ROLLUP_TTL}'"),
    )
}

fn metric_rollup_flow(
    name: &str,
    source: &str,
    sink: &str,
    tags: &[&str],
    metrics: &[&str],
) -> String {
    let outputs: Vec<String> = metrics
        .iter()
        .flat_map(|m| {
            [
                format!("avg({m}) AS {m}_avg"),
                format!("max({m}) AS {m}_max"),
            ]
        })
        .chain(["count(*) AS samples".to_owned()])
        .collect();
    let outputs: Vec<&str> = outputs.iter().map(String::as_str).collect();
    Flow {
        name,
        source,
        sink,
        every: "5m",
        comment: "Five-minute averages and maxima, kept one year",
        keys: tags,
        outputs: &outputs,
        window: &format!("date_bin('5 minutes'::INTERVAL, {TIME_COLUMN})"),
    }
    .sql()
}

struct Flow<'a> {
    name: &'a str,
    source: &'a str,
    sink: &'a str,
    every: &'a str,
    comment: &'a str,
    keys: &'a [&'a str],
    outputs: &'a [&'a str],
    window: &'a str,
}

impl Flow<'_> {
    fn sql(&self) -> String {
        let select: Vec<&str> = self.keys.iter().chain(self.outputs).copied().collect();
        format!(
            "CREATE FLOW IF NOT EXISTS {}\nSINK TO {}\nEXPIRE AFTER '24h'\nEVAL INTERVAL '{}'\nCOMMENT '{}'\nAS\nSELECT\n  {},\n  {} AS time_window\nFROM {}\nGROUP BY {}, time_window",
            self.name,
            self.sink,
            self.every,
            self.comment,
            select.join(",\n  "),
            self.window,
            self.source,
            self.keys.join(", "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_are_idempotent_and_ordered() {
        let statements = schema_statements();
        assert_eq!(statements.len(), 13);
        let position = |needle: &str| statements.iter().position(|s| s.contains(needle)).unwrap();
        for s in &statements {
            assert!(
                s.starts_with("CREATE TABLE IF NOT EXISTS ")
                    || s.starts_with("CREATE FLOW IF NOT EXISTS "),
                "{s}"
            );
        }
        assert!(
            position("CREATE TABLE IF NOT EXISTS celliary_node_5m")
                < position("SINK TO celliary_node_5m")
        );
        assert!(
            position("CREATE TABLE IF NOT EXISTS celliary_logs_masked")
                < position("SINK TO celliary_logs_masked")
        );
        assert!(
            position("CREATE TABLE IF NOT EXISTS celliary_logs (")
                < position("FROM celliary_logs\n")
        );
    }

    #[test]
    fn node_table_snapshot() {
        assert!(schema_statements()[0].contains("  \"server\" STRING,\n"));
        assert_eq!(
            schema_statements()[0].replace('"', ""),
            "CREATE TABLE IF NOT EXISTS celliary_node (
  cell STRING,
  site STRING,
  server STRING,
  cpu_percent DOUBLE,
  memory_used_bytes DOUBLE,
  memory_total_bytes DOUBLE,
  disk_used_bytes DOUBLE,
  disk_total_bytes DOUBLE,
  net_in_bytes_per_sec DOUBLE,
  net_out_bytes_per_sec DOUBLE,
  load1 DOUBLE,
  greptime_timestamp TIMESTAMP(9) TIME INDEX,
  PRIMARY KEY (cell, site, server)
) WITH (ttl = '30d')"
        );
    }

    #[test]
    fn log_tables_snapshot() {
        let statements = schema_statements();
        assert_eq!(
            statements[3].replace('"', ""),
            "CREATE TABLE IF NOT EXISTS celliary_logs (
  cell STRING,
  server STRING,
  level STRING,
  app STRING,
  component STRING,
  severity STRING,
  message STRING FULLTEXT INDEX WITH (backend = 'bloom', analyzer = 'English', case_sensitive = 'false'),
  trace_id STRING SKIPPING INDEX WITH (type = 'BLOOM', granularity = 10240, false_positive_rate = 0.01),
  greptime_timestamp TIMESTAMP(9) TIME INDEX,
  PRIMARY KEY (cell, server, level, app, component, severity)
) WITH (ttl = '7d', 'append_mode' = 'true')"
        );
        assert!(
            statements[4].contains("\"lines\" BIGINT,\n  \"time_window\" TIMESTAMP(9) TIME INDEX")
        );
        assert!(statements[4].ends_with(") WITH (ttl = '30d')"));
    }

    #[test]
    fn rollup_flow_snapshot() {
        assert_eq!(
            schema_statements()[11],
            "CREATE FLOW IF NOT EXISTS celliary_probe_rollup
SINK TO celliary_probe_5m
EXPIRE AFTER '24h'
EVAL INTERVAL '5m'
COMMENT 'Five-minute probe round trips, kept one year'
AS
SELECT
  from_cell,
  to_cell,
  from_server,
  to_server,
  avg(rtt_ms) AS rtt_ms_avg,
  max(rtt_ms) AS rtt_ms_max,
  count(*) AS probes,
  sum(CASE WHEN lost THEN 1 ELSE 0 END) AS lost,
  date_bin('5 minutes'::INTERVAL, greptime_timestamp) AS time_window
FROM celliary_probe
GROUP BY from_cell, to_cell, from_server, to_server, time_window"
        );
    }

    #[test]
    fn rollup_columns_follow_the_sink_order() {
        let statements = schema_statements();
        let sink = &statements[6];
        let flow = &statements[9];
        let sink_columns: Vec<&str> = sink
            .lines()
            .skip(1)
            .filter_map(|l| l.trim().split(' ').next())
            .map(|c| c.trim_matches('"'))
            .filter(|c| !c.is_empty() && *c != "PRIMARY" && *c != ")")
            .collect();
        let flow_columns: Vec<&str> = flow
            .lines()
            .skip_while(|l| *l != "SELECT")
            .skip(1)
            .take_while(|l| !l.starts_with("FROM"))
            .map(|l| l.trim().trim_end_matches(',').rsplit(' ').next().unwrap())
            .collect();
        assert_eq!(sink_columns, flow_columns);
    }

    #[test]
    fn mask_flow_uses_regexp_replace_and_keeps_order() {
        let mask = &schema_statements()[12];
        assert!(mask.starts_with(
            "CREATE FLOW IF NOT EXISTS celliary_logs_mask\nSINK TO celliary_logs_masked\n"
        ));
        assert!(mask.contains("CAST(string_agg(regexp_replace(regexp_replace(message, "));
        assert!(
            mask.contains("date_bin('1 millisecond'::INTERVAL, greptime_timestamp) AS time_window")
        );
        assert!(
            mask.ends_with("GROUP BY cell, server, level, app, component, severity, time_window")
        );
    }

    #[test]
    fn red_flow_snapshot() {
        let statements = trace_schema_statements(TRACE_TABLE);
        assert_eq!(
            statements[0].replace('"', ""),
            "CREATE TABLE IF NOT EXISTS celliary_span_red_1m (
  service_name STRING,
  span_kind STRING,
  requests BIGINT,
  errors BIGINT,
  latency_sketch BINARY,
  time_window TIMESTAMP(9) TIME INDEX,
  PRIMARY KEY (service_name, span_kind)
) WITH (ttl = '30d')"
        );
        assert_eq!(
            statements[1],
            "CREATE FLOW IF NOT EXISTS celliary_span_red
SINK TO celliary_span_red_1m
EXPIRE AFTER '24h'
EVAL INTERVAL '1m'
COMMENT 'Requests, errors and a latency sketch per service and span kind per minute'
AS
SELECT
  service_name,
  span_kind,
  count(*) AS requests,
  sum(CASE WHEN span_status_code = 'STATUS_CODE_ERROR' THEN 1 ELSE 0 END) AS errors,
  uddsketch_state(1024, 0.01, CAST(duration_nano AS DOUBLE) / 1000000.0) AS latency_sketch,
  date_bin('1 minutes'::INTERVAL, \"timestamp\") AS time_window
FROM opentelemetry_traces
GROUP BY service_name, span_kind, time_window"
        );
    }
}
