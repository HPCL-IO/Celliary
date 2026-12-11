use crate::client::base_url_checked;
use crate::schema::{
    LOG_TABLE, NODE_TABLE, PROBE_TABLE, SKETCH, SPAN_RED_TABLE, TIME_COLUMN, TRACE_TABLE,
};
use crate::sql::{InvalidInput, identifier};
use serde_json::{Value, json};

pub const GRAFANA_PLUGIN_ID: &str = "info8fcc-greptimedb-datasource";
pub const GRAFANA_UNSIGNED_PLUGINS_ENV: &str = "GF_PLUGINS_ALLOW_LOADING_UNSIGNED_PLUGINS";
pub const GREPTIME_DATASOURCE_UID: &str = "celliary-greptimedb";
pub const JAEGER_DATASOURCE_UID: &str = "celliary-jaeger";

const TIME_SERIES: u8 = 0;
const TABLE: u8 = 1;
const LOGS: u8 = 2;

pub fn grafana_datasources_yaml(
    greptime_url: &str,
    database: &str,
) -> Result<String, InvalidInput> {
    let url = base_url_checked(greptime_url)?;
    let db = identifier("database", database)?;
    let q = |s: &str| serde_json::to_string(s).expect("strings serialize");
    Ok(format!(
        "apiVersion: 1
datasources:
  - name: \"Celliary GreptimeDB\"
    type: {plugin}
    uid: {greptime_uid}
    access: \"proxy\"
    url: {url}
    isDefault: true
    editable: false
    jsonData:
      host: {url}
      defaultDatabase: {db}
      logs:
        defaultDatabase: {db}
        defaultTable: {logs}
        timeColumn: {time}
        messageColumn: \"message\"
        levelColumn: \"severity\"
        traceIdColumn: \"trace_id\"
      traces:
        defaultDatabase: {db}
        defaultTable: {traces}
        durationColumn: \"duration_nano\"
        durationUnit: \"nanoseconds\"
        operationNameColumn: \"span_name\"
        parentSpanIdColumn: \"parent_span_id\"
        serviceNameColumn: \"service_name\"
        spanIdColumn: \"span_id\"
        startTimeColumn: \"timestamp\"
        traceIdColumn: \"trace_id\"
        tagsColumn: \"span_attributes\"
        serviceTagsColumn: \"resource_attributes\"
        eventsColumnPrefix: \"span_events\"
  - name: \"Celliary traces (Jaeger API)\"
    type: \"jaeger\"
    uid: {jaeger_uid}
    access: \"proxy\"
    url: {jaeger_url}
    editable: false
    jsonData:
      httpHeaderName1: \"x-greptime-db-name\"
      httpHeaderName2: \"x-greptime-trace-table-name\"
    secureJsonData:
      httpHeaderValue1: {db}
      httpHeaderValue2: {traces}
",
        plugin = q(GRAFANA_PLUGIN_ID),
        greptime_uid = q(GREPTIME_DATASOURCE_UID),
        jaeger_uid = q(JAEGER_DATASOURCE_UID),
        url = q(&url),
        jaeger_url = q(&format!("{url}/v1/jaeger")),
        db = q(&db),
        logs = q(LOG_TABLE),
        time = q(TIME_COLUMN),
        traces = q(TRACE_TABLE),
    ))
}

pub fn cell_overview_dashboard() -> Value {
    let bucket =
        |time: &str| format!("date_bin('$__interval_ms milliseconds'::INTERVAL, {time}) AS ts");
    let node = |values: &str| {
        format!(
            "SELECT {}, cell, {values}\nFROM {NODE_TABLE}\nWHERE $__timeFilter({TIME_COLUMN})\nGROUP BY ts, cell\nORDER BY ts",
            bucket(TIME_COLUMN)
        )
    };
    dashboard(
        "celliary-cell-overview",
        "Celliary: cells",
        vec![
            panel(
                1,
                "CPU by cell",
                "timeseries",
                TIME_SERIES,
                "percent",
                (0, 0, 12, 8),
                &node("avg(cpu_percent) AS cpu"),
            ),
            panel(
                2,
                "Memory used by cell",
                "timeseries",
                TIME_SERIES,
                "percent",
                (12, 0, 12, 8),
                &node(
                    "100.0 * sum(memory_used_bytes) / NULLIF(sum(memory_total_bytes), 0) AS memory",
                ),
            ),
            panel(
                3,
                "Disk used by cell",
                "timeseries",
                TIME_SERIES,
                "percent",
                (0, 8, 12, 8),
                &node("100.0 * sum(disk_used_bytes) / NULLIF(sum(disk_total_bytes), 0) AS disk"),
            ),
            panel(
                4,
                "Network by cell",
                "timeseries",
                TIME_SERIES,
                "Bps",
                (12, 8, 12, 8),
                &format!(
                    "SELECT ts, cell, sum(net_in) AS \"in\", sum(net_out) AS \"out\"\nFROM (\n  SELECT {}, cell, server,\n    avg(net_in_bytes_per_sec) AS net_in, avg(net_out_bytes_per_sec) AS net_out\n  FROM {NODE_TABLE}\n  WHERE $__timeFilter({TIME_COLUMN})\n  GROUP BY ts, cell, server\n) AS per_server\nGROUP BY ts, cell\nORDER BY ts",
                    bucket(TIME_COLUMN)
                ),
            ),
            panel(
                5,
                "Probe round trip by cell pair",
                "timeseries",
                TIME_SERIES,
                "ms",
                (0, 16, 12, 8),
                &format!(
                    "SELECT {}, concat(from_cell, ' -> ', to_cell) AS path, avg(rtt_ms) AS rtt\nFROM {PROBE_TABLE}\nWHERE $__timeFilter({TIME_COLUMN})\nGROUP BY ts, path\nORDER BY ts",
                    bucket(TIME_COLUMN)
                ),
            ),
            panel(
                6,
                "Probe loss by cell pair",
                "timeseries",
                TIME_SERIES,
                "percent",
                (12, 16, 12, 8),
                &format!(
                    "SELECT {}, concat(from_cell, ' -> ', to_cell) AS path,\n  100.0 * sum(CASE WHEN lost THEN 1 ELSE 0 END) / count(*) AS loss\nFROM {PROBE_TABLE}\nWHERE $__timeFilter({TIME_COLUMN})\nGROUP BY ts, path\nORDER BY ts",
                    bucket(TIME_COLUMN)
                ),
            ),
        ],
    )
}

pub fn apm_dashboard() -> Value {
    let entry = "span_kind IN ('SPAN_KIND_SERVER', 'SPAN_KIND_CONSUMER')";
    let red = |values: &str| {
        format!(
            "SELECT time_window AS ts, service_name, {values}\nFROM {SPAN_RED_TABLE}\nWHERE $__timeFilter(time_window) AND {entry}\nGROUP BY ts, service_name\nORDER BY ts"
        )
    };
    let quantile =
        |q: &str| format!("uddsketch_calc({q}, uddsketch_merge({SKETCH}, latency_sketch))");
    dashboard(
        "celliary-apm",
        "Celliary: services",
        vec![
            panel(
                1,
                "Requests per second",
                "timeseries",
                TIME_SERIES,
                "reqps",
                (0, 0, 8, 8),
                &red("sum(requests) / 60.0 AS rps"),
            ),
            panel(
                2,
                "Error rate",
                "timeseries",
                TIME_SERIES,
                "percentunit",
                (8, 0, 8, 8),
                &red("sum(errors) * 1.0 / NULLIF(sum(requests), 0) AS error_rate"),
            ),
            panel(
                3,
                "Latency p95",
                "timeseries",
                TIME_SERIES,
                "ms",
                (16, 0, 8, 8),
                &red(&format!("{} AS p95", quantile("0.95"))),
            ),
            panel(
                4,
                "Services",
                "table",
                TABLE,
                "none",
                (0, 8, 24, 8),
                &format!(
                    "SELECT service_name, sum(requests) AS requests, sum(errors) AS errors,\n  sum(errors) * 1.0 / NULLIF(sum(requests), 0) AS error_rate,\n  {} AS p50_ms, {} AS p95_ms, {} AS p99_ms\nFROM {SPAN_RED_TABLE}\nWHERE $__timeFilter(time_window) AND {entry}\nGROUP BY service_name\nORDER BY requests DESC",
                    quantile("0.5"),
                    quantile("0.95"),
                    quantile("0.99"),
                ),
            ),
            panel(
                5,
                "Error logs",
                "logs",
                LOGS,
                "none",
                (0, 16, 24, 10),
                &format!(
                    "SELECT {TIME_COLUMN} AS \"timestamp\", severity AS level, message AS body,\n  cell, server, app, component, trace_id\nFROM {LOG_TABLE}\nWHERE $__timeFilter({TIME_COLUMN}) AND severity IN ('error', 'fatal')\nORDER BY {TIME_COLUMN} DESC\nLIMIT 500"
                ),
            ),
        ],
    )
}

fn datasource() -> Value {
    json!({ "type": GRAFANA_PLUGIN_ID, "uid": GREPTIME_DATASOURCE_UID })
}

fn panel(
    id: u32,
    title: &str,
    kind: &str,
    format: u8,
    unit: &str,
    grid: (u32, u32, u32, u32),
    sql: &str,
) -> Value {
    let (x, y, w, h) = grid;
    let options = match kind {
        "logs" => {
            json!({ "showTime": true, "wrapLogMessage": true, "sortOrder": "Descending", "enableLogDetails": true })
        }
        "timeseries" => {
            json!({ "legend": { "displayMode": "table", "placement": "bottom", "calcs": ["mean", "max"] } })
        }
        _ => json!({}),
    };
    json!({
        "id": id,
        "type": kind,
        "title": title,
        "gridPos": { "x": x, "y": y, "w": w, "h": h },
        "datasource": datasource(),
        "fieldConfig": { "defaults": { "unit": unit }, "overrides": [] },
        "options": options,
        "targets": [{
            "refId": "A",
            "datasource": datasource(),
            "editorType": "sql",
            "format": format,
            "rawSql": sql,
        }],
    })
}

fn dashboard(uid: &str, title: &str, panels: Vec<Value>) -> Value {
    json!({
        "uid": uid,
        "title": title,
        "tags": ["celliary"],
        "timezone": "utc",
        "editable": false,
        "schemaVersion": 39,
        "version": 1,
        "refresh": "1m",
        "time": { "from": "now-6h", "to": "now" },
        "annotations": { "list": [] },
        "templating": { "list": [] },
        "panels": panels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::schema_statements;

    #[test]
    fn datasources_yaml_is_valid_and_complete() {
        let yaml = grafana_datasources_yaml("http://greptime:4000/", "celliary").unwrap();
        let doc: Value = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(doc["apiVersion"], 1);
        let greptime = &doc["datasources"][0];
        assert_eq!(greptime["type"], GRAFANA_PLUGIN_ID);
        assert_eq!(greptime["url"], "http://greptime:4000");
        assert_eq!(greptime["jsonData"]["defaultDatabase"], "celliary");
        assert_eq!(greptime["jsonData"]["logs"]["defaultTable"], LOG_TABLE);
        assert_eq!(greptime["jsonData"]["traces"]["defaultTable"], TRACE_TABLE);
        assert_eq!(greptime["isDefault"], true);
        let jaeger = &doc["datasources"][1];
        assert_eq!(jaeger["type"], "jaeger");
        assert_eq!(jaeger["url"], "http://greptime:4000/v1/jaeger");
        assert_eq!(jaeger["jsonData"]["httpHeaderName1"], "x-greptime-db-name");
        assert_eq!(jaeger["secureJsonData"]["httpHeaderValue1"], "celliary");
        assert_eq!(jaeger["secureJsonData"]["httpHeaderValue2"], TRACE_TABLE);
    }

    #[test]
    fn datasources_yaml_rejects_injection() {
        assert!(grafana_datasources_yaml("http://greptime:4000", "x\"\n  evil: true").is_err());
        assert!(grafana_datasources_yaml("http://greptime:4000\"\nevil: 1", "celliary").is_err());
        assert!(grafana_datasources_yaml("javascript:alert(1)", "celliary").is_err());
    }

    #[test]
    fn dashboards_are_valid_json_and_use_known_tables() {
        let tables: Vec<String> = schema_statements()
            .iter()
            .chain(crate::Queries::default().trace_schema_statements().iter())
            .filter_map(|s| s.strip_prefix("CREATE TABLE IF NOT EXISTS "))
            .map(|s| s.split(' ').next().unwrap().to_owned())
            .collect();
        for board in [cell_overview_dashboard(), apm_dashboard()] {
            let text = serde_json::to_string_pretty(&board).unwrap();
            let back: Value = serde_json::from_str(&text).unwrap();
            let panels = back["panels"].as_array().unwrap();
            assert!(!panels.is_empty());
            let mut ids: Vec<u64> = panels.iter().map(|p| p["id"].as_u64().unwrap()).collect();
            ids.dedup();
            assert_eq!(ids.len(), panels.len());
            for p in panels {
                assert_eq!(p["datasource"]["uid"], GREPTIME_DATASOURCE_UID);
                let target = &p["targets"][0];
                assert_eq!(target["editorType"], "sql");
                let sql = target["rawSql"].as_str().unwrap();
                assert!(sql.contains("$__timeFilter("), "{sql}");
                let from = sql
                    .split("FROM ")
                    .nth(1)
                    .unwrap()
                    .split(['\n', ' '])
                    .next()
                    .unwrap();
                let from = if from == "(" {
                    sql.split("FROM ")
                        .nth(2)
                        .unwrap()
                        .split(['\n', ' '])
                        .next()
                        .unwrap()
                } else {
                    from
                };
                assert!(tables.iter().any(|t| t == from), "{from}");
            }
        }
        assert_eq!(apm_dashboard()["panels"][4]["type"], "logs");
        assert_eq!(apm_dashboard()["panels"][4]["targets"][0]["format"], 2);
    }
}
