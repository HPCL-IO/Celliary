use crate::client::QueryResult;
use crate::records::Severity;
use crate::schema::{
    LOG_TABLE, MASK_AFTER_SECS, MASKED_LOG_TABLE, NODE_ROLLUP_TABLE, NODE_TABLE, NodeMetric,
    RAW_TTL, ROLLUP_SECS, SKETCH, SPAN_RED_TABLE, TIME_COLUMN, TRACE_TABLE,
    trace_schema_statements,
};
use crate::sql::{
    InvalidInput, ParseError, Query, ago, identifier, interval, invalid, sql_string, window_secs,
};
use celliary_core::{AppId, CellId, LevelId, ServerId};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;

const ENTRY_SPANS: &str = "span_kind IN ('SPAN_KIND_SERVER', 'SPAN_KIND_CONSUMER')";
const ERROR_STATUS: &str = "span_status_code = 'STATUS_CODE_ERROR'";
const MAX_POINTS: u64 = 11_000;
const MAX_TERMS: usize = 16;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceRed {
    pub service: Option<String>,
    pub requests: u64,
    pub requests_per_sec: f64,
    pub errors: u64,
    pub error_rate: f64,
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceEdge {
    pub caller: String,
    pub callee: String,
    pub calls: u64,
    pub errors: u64,
    pub p95_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpanStatus {
    Unset,
    Ok,
    Error,
}

impl SpanStatus {
    fn from_code(code: Option<&str>) -> Self {
        match code {
            Some("STATUS_CODE_OK") => Self::Ok,
            Some("STATUS_CODE_ERROR") => Self::Error,
            _ => Self::Unset,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TraceSpan {
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub service: Option<String>,
    pub name: String,
    pub kind: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    pub offset_ms: f64,
    pub duration_ms: f64,
    pub depth: usize,
    pub status: SpanStatus,
    pub status_message: Option<String>,
    pub attributes: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Trace {
    pub trace_id: String,
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    pub duration_ms: f64,
    pub services: Vec<String>,
    pub spans: Vec<TraceSpan>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlowSpan {
    pub trace_id: String,
    pub span_id: String,
    pub service: Option<String>,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub start: OffsetDateTime,
    pub duration_ms: f64,
    pub status: SpanStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ErrorGroup {
    pub service: Option<String>,
    pub operation: String,
    pub message: Option<String>,
    pub occurrences: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen: OffsetDateTime,
    pub sample_trace_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFilters {
    pub cell: Option<CellId>,
    pub server: Option<ServerId>,
    pub level: Option<LevelId>,
    pub app: Option<AppId>,
    pub min_severity: Option<Severity>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogEntry {
    #[serde(with = "time::serde::rfc3339")]
    pub ts: OffsetDateTime,
    pub cell: Option<String>,
    pub server: Option<String>,
    pub level: Option<String>,
    pub app: Option<String>,
    pub component: Option<String>,
    pub severity: Option<String>,
    pub message: String,
    pub trace_id: Option<String>,
    pub lines: u64,
    pub masked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Point {
    #[serde(with = "time::serde::rfc3339")]
    pub ts: OffsetDateTime,
    pub value: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queries {
    traces: String,
}

impl Default for Queries {
    fn default() -> Self {
        Self {
            traces: TRACE_TABLE.to_owned(),
        }
    }
}

impl Queries {
    pub fn new(trace_table: &str) -> Result<Self, InvalidInput> {
        Ok(Self {
            traces: identifier("trace table", trace_table)?,
        })
    }

    pub fn trace_table(&self) -> &str {
        &self.traces
    }

    pub fn trace_schema_statements(&self) -> Vec<String> {
        trace_schema_statements(&self.traces)
    }

    pub fn services_red(&self, window: Duration) -> Result<Query<Vec<ServiceRed>>, InvalidInput> {
        let secs = window_secs("window", window)?;
        let quantile =
            |q: &str| format!("uddsketch_calc({q}, uddsketch_merge({SKETCH}, latency_sketch))");
        let sql = format!(
            "SELECT service_name, sum(requests) AS requests, sum(errors) AS errors,\n  {} AS p50_ms,\n  {} AS p95_ms,\n  {} AS p99_ms\nFROM {SPAN_RED_TABLE}\nWHERE time_window >= {} AND {ENTRY_SPANS}\nGROUP BY service_name\nORDER BY requests DESC\nLIMIT 1000",
            quantile("0.5"),
            quantile("0.95"),
            quantile("0.99"),
            ago(secs),
        );
        Ok(Query::new(sql, move |result| {
            rows(result)
                .map(|row| {
                    let requests = row.count("requests")?;
                    let errors = row.count("errors")?;
                    Ok(ServiceRed {
                        service: row.opt_str("service_name")?,
                        requests,
                        requests_per_sec: requests as f64 / secs as f64,
                        errors,
                        error_rate: if requests == 0 {
                            0.0
                        } else {
                            errors as f64 / requests as f64
                        },
                        p50_ms: row.opt_f64("p50_ms")?,
                        p95_ms: row.opt_f64("p95_ms")?,
                        p99_ms: row.opt_f64("p99_ms")?,
                    })
                })
                .collect()
        }))
    }

    pub fn service_map(&self, window: Duration) -> Result<Query<Vec<ServiceEdge>>, InvalidInput> {
        let secs = window_secs("window", window)?;
        let t = &self.traces;
        let sql = format!(
            "SELECT p.service_name AS caller, c.service_name AS callee, count(*) AS calls,\n  sum(CASE WHEN c.span_status_code = 'STATUS_CODE_ERROR' THEN 1 ELSE 0 END) AS errors,\n  uddsketch_calc(0.95, uddsketch_state({SKETCH}, CAST(c.duration_nano AS DOUBLE) / 1000000.0)) AS p95_ms\nFROM {t} AS c\nJOIN {t} AS p ON c.trace_id = p.trace_id AND c.parent_span_id = p.span_id\nWHERE c.\"timestamp\" >= {}\n  AND p.\"timestamp\" >= {}\n  AND c.service_name <> p.service_name\nGROUP BY p.service_name, c.service_name\nORDER BY calls DESC\nLIMIT 1000",
            ago(secs),
            ago(secs + 300),
        );
        Ok(Query::new(sql, |result| {
            rows(result)
                .map(|row| {
                    Ok(ServiceEdge {
                        caller: row.string("caller")?,
                        callee: row.string("callee")?,
                        calls: row.count("calls")?,
                        errors: row.count("errors")?,
                        p95_ms: row.opt_f64("p95_ms")?,
                    })
                })
                .collect()
        }))
    }

    pub fn trace(&self, trace_id: &str) -> Result<Query<Option<Trace>>, InvalidInput> {
        let trace_id = trace_id.trim().to_ascii_lowercase();
        if trace_id.len() != 32 || !trace_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("trace id", "must be 32 hexadecimal characters"));
        }
        let sql = format!(
            "SELECT *\nFROM {}\nWHERE trace_id = {}\nORDER BY \"timestamp\"\nLIMIT 10000",
            self.traces,
            sql_string("trace id", &trace_id)?,
        );
        Ok(Query::new(sql, move |result| {
            let spans = rows(result)
                .map(|row| {
                    Ok(TraceSpan {
                        span_id: row.string("span_id")?,
                        parent_span_id: row.opt_str("parent_span_id")?.filter(|p| !p.is_empty()),
                        service: row.opt_str("service_name")?,
                        name: row.opt_str("span_name")?.unwrap_or_default(),
                        kind: row.opt_str("span_kind")?,
                        start: row.time("timestamp")?,
                        offset_ms: 0.0,
                        duration_ms: row.nanos_as_ms("duration_nano")?,
                        depth: 0,
                        status: SpanStatus::from_code(row.opt_str("span_status_code")?.as_deref()),
                        status_message: row.opt_str("span_status_message")?,
                        attributes: row.attributes("span_attributes")?,
                    })
                })
                .collect::<Result<Vec<_>, ParseError>>()?;
            Ok(build_trace(&trace_id, spans))
        }))
    }

    pub fn slow_traces(
        &self,
        service: Option<&str>,
        window: Duration,
        limit: u32,
    ) -> Result<Query<Vec<SlowSpan>>, InvalidInput> {
        let secs = window_secs("window", window)?;
        let service = match service {
            Some(s) => format!("service_name = {}\n  AND ", service_literal(s)?),
            None => String::new(),
        };
        let sql = format!(
            "SELECT trace_id, span_id, service_name, span_name, \"timestamp\", duration_nano, span_status_code\nFROM {}\nWHERE {service}{ENTRY_SPANS}\n  AND \"timestamp\" >= {}\nORDER BY duration_nano DESC\nLIMIT {}",
            self.traces,
            ago(secs),
            checked_limit(limit)?,
        );
        Ok(Query::new(sql, |result| {
            rows(result)
                .map(|row| {
                    Ok(SlowSpan {
                        trace_id: row.string("trace_id")?,
                        span_id: row.string("span_id")?,
                        service: row.opt_str("service_name")?,
                        name: row.opt_str("span_name")?.unwrap_or_default(),
                        start: row.time("timestamp")?,
                        duration_ms: row.nanos_as_ms("duration_nano")?,
                        status: SpanStatus::from_code(row.opt_str("span_status_code")?.as_deref()),
                    })
                })
                .collect()
        }))
    }

    pub fn errors(
        &self,
        window: Duration,
        service: Option<&str>,
    ) -> Result<Query<Vec<ErrorGroup>>, InvalidInput> {
        let secs = window_secs("window", window)?;
        let service = match service {
            Some(s) => format!("\n  AND service_name = {}", service_literal(s)?),
            None => String::new(),
        };
        let sql = format!(
            "SELECT service_name, span_name, span_status_message, count(*) AS occurrences,\n  max(\"timestamp\") AS last_seen, max(trace_id) AS sample_trace_id\nFROM {}\nWHERE {ERROR_STATUS}\n  AND \"timestamp\" >= {}{service}\nGROUP BY service_name, span_name, span_status_message\nORDER BY occurrences DESC\nLIMIT 200",
            self.traces,
            ago(secs),
        );
        Ok(Query::new(sql, |result| {
            rows(result)
                .map(|row| {
                    Ok(ErrorGroup {
                        service: row.opt_str("service_name")?,
                        operation: row.opt_str("span_name")?.unwrap_or_default(),
                        message: row
                            .opt_str("span_status_message")?
                            .filter(|m| !m.is_empty()),
                        occurrences: row.count("occurrences")?,
                        last_seen: row.time("last_seen")?,
                        sample_trace_id: row.opt_str("sample_trace_id")?,
                    })
                })
                .collect()
        }))
    }

    pub fn log_search(
        &self,
        text: &str,
        filters: &LogFilters,
        since: OffsetDateTime,
        limit: u32,
    ) -> Result<Query<Vec<LogEntry>>, InvalidInput> {
        let mut conditions = Vec::new();
        let mut eq = |column: &str, value: Option<&str>| -> Result<(), InvalidInput> {
            if let Some(v) = value {
                conditions.push(format!("{column} = {}", sql_string("filter", v)?));
            }
            Ok(())
        };
        eq("cell", filters.cell.as_ref().map(CellId::as_str))?;
        eq("server", filters.server.as_ref().map(ServerId::as_str))?;
        eq("level", filters.level.as_ref().map(LevelId::as_str))?;
        eq("app", filters.app.as_ref().map(AppId::as_str))?;
        if let Some(min) = filters.min_severity {
            let list: Vec<String> = min.and_above().map(|s| format!("'{s}'")).collect();
            conditions.push(format!("severity IN ({})", list.join(", ")));
        }
        for (negated, term) in search_terms(text)? {
            let not = if negated { "NOT " } else { "" };
            conditions.push(format!(
                "{not}matches_term(lower(message), {})",
                sql_string("search text", &term)?
            ));
        }
        let extra: String = conditions
            .iter()
            .map(|c| format!("\n    AND {c}"))
            .collect();
        let since_ms = since.unix_timestamp_nanos().div_euclid(1_000_000);
        let from = |column: &str| format!("{column} >= to_timestamp_millis({since_ms})");
        let columns = "cell, server, level, app, component, severity, message, trace_id";
        let sql = format!(
            "SELECT {TIME_COLUMN} AS ts, {columns}, 1 AS lines, false AS masked\n  FROM {LOG_TABLE}\n  WHERE {}\n    AND {TIME_COLUMN} >= {}{extra}\nUNION ALL\nSELECT time_window AS ts, {columns}, lines, true AS masked\n  FROM {MASKED_LOG_TABLE}\n  WHERE {}\n    AND time_window < {}{extra}\nORDER BY ts DESC\nLIMIT {}",
            from(TIME_COLUMN),
            ago(MASK_AFTER_SECS),
            from("time_window"),
            ago(MASK_AFTER_SECS),
            checked_limit(limit)?,
        );
        Ok(Query::new(sql, |result| {
            rows(result)
                .map(|row| {
                    Ok(LogEntry {
                        ts: row.time("ts")?,
                        cell: row.opt_str("cell")?,
                        server: row.opt_str("server")?,
                        level: row.opt_str("level")?,
                        app: row.opt_str("app")?,
                        component: row.opt_str("component")?,
                        severity: row.opt_str("severity")?,
                        message: row.opt_str("message")?.unwrap_or_default(),
                        trace_id: row.opt_str("trace_id")?,
                        lines: row.count("lines")?,
                        masked: row.bool("masked")?,
                    })
                })
                .collect()
        }))
    }

    pub fn node_series(
        &self,
        server: &ServerId,
        metric: NodeMetric,
        window: Duration,
        step: Duration,
    ) -> Result<Query<Vec<Point>>, InvalidInput> {
        let secs = window_secs("window", window)?;
        let step = window_secs("step", step)?;
        if secs / step > MAX_POINTS {
            return Err(invalid(
                "step",
                format!("too small for the window: more than {MAX_POINTS} points"),
            ));
        }
        let raw_days: u64 = RAW_TTL
            .trim_end_matches('d')
            .parse()
            .expect("raw TTL is in days");
        let (table, column, time) = if step >= ROLLUP_SECS || secs > raw_days * 86_400 {
            (
                NODE_ROLLUP_TABLE,
                format!("{}_avg", metric.column()),
                "time_window",
            )
        } else {
            (NODE_TABLE, metric.column().to_owned(), TIME_COLUMN)
        };
        let sql = format!(
            "SELECT date_bin({}, {time}) AS bucket, avg({column}) AS value\nFROM {table}\nWHERE server = {}\n  AND {time} >= {}\nGROUP BY bucket\nORDER BY bucket",
            interval(step),
            sql_string("server", server.as_str())?,
            ago(secs),
        );
        Ok(Query::new(sql, |result| {
            rows(result)
                .map(|row| {
                    Ok(Point {
                        ts: row.time("bucket")?,
                        value: row.opt_f64("value")?,
                    })
                })
                .collect()
        }))
    }
}

fn service_literal(service: &str) -> Result<String, InvalidInput> {
    if service.is_empty() || service.len() > 256 {
        return Err(invalid("service", "must be 1 to 256 bytes"));
    }
    sql_string("service", service)
}

fn checked_limit(limit: u32) -> Result<u32, InvalidInput> {
    if (1..=1000).contains(&limit) {
        Ok(limit)
    } else {
        Err(invalid("limit", "must be between 1 and 1000"))
    }
}

pub fn search_terms(text: &str) -> Result<Vec<(bool, String)>, InvalidInput> {
    let mut terms = Vec::new();
    let mut chars = text.trim().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let negated = c == '-';
        if negated {
            chars.next();
        }
        let term: String = if chars.peek() == Some(&'"') {
            chars.next();
            let phrase: String = chars.by_ref().take_while(|c| *c != '"').collect();
            phrase.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            let mut word = String::new();
            while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
                word.push(c);
            }
            word
        };
        if term.is_empty() {
            continue;
        }
        sql_string("search text", &term)?;
        terms.push((negated, term.to_lowercase()));
    }
    if terms.len() > MAX_TERMS {
        return Err(invalid(
            "search text",
            format!("more than {MAX_TERMS} terms"),
        ));
    }
    Ok(terms)
}

fn build_trace(trace_id: &str, spans: Vec<TraceSpan>) -> Option<Trace> {
    let start = spans.iter().map(|s| s.start).min()?;
    let end = spans
        .iter()
        .map(|s| s.start + time::Duration::seconds_f64(s.duration_ms / 1000.0))
        .max()?;
    let ids: HashSet<&str> = spans.iter().map(|s| s.span_id.as_str()).collect();
    let mut children: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
    for (i, span) in spans.iter().enumerate() {
        let parent = span
            .parent_span_id
            .as_deref()
            .filter(|p| *p != span.span_id && ids.contains(p));
        children.entry(parent).or_default().push(i);
    }
    for list in children.values_mut() {
        list.sort_by_key(|&i| (spans[i].start, i));
    }
    let mut placed = vec![None; spans.len()];
    let mut order = Vec::with_capacity(spans.len());
    let mut stack: Vec<(usize, usize)> = children
        .get(&None)
        .map(|roots| roots.iter().rev().map(|&i| (i, 0)).collect())
        .unwrap_or_default();
    while let Some((i, depth)) = stack.pop() {
        if placed[i].is_some() {
            continue;
        }
        placed[i] = Some(depth);
        order.push(i);
        if let Some(kids) = children.get(&Some(spans[i].span_id.as_str())) {
            stack.extend(kids.iter().rev().map(|&k| (k, depth + 1)));
        }
    }
    order.extend((0..spans.len()).filter(|&i| placed[i].is_none()));
    let mut services: Vec<String> = spans.iter().filter_map(|s| s.service.clone()).collect();
    services.sort();
    services.dedup();
    let mut slots: Vec<Option<TraceSpan>> = spans.into_iter().map(Some).collect();
    let spans = order
        .into_iter()
        .map(|i| {
            let mut span = slots[i].take().expect("each span is placed once");
            span.depth = placed[i].unwrap_or(0);
            span.offset_ms = (span.start - start).as_seconds_f64() * 1000.0;
            span
        })
        .collect();
    Some(Trace {
        trace_id: trace_id.to_owned(),
        start,
        duration_ms: (end - start).as_seconds_f64() * 1000.0,
        services,
        spans,
    })
}

fn rows(result: &QueryResult) -> impl Iterator<Item = Row<'_>> {
    result.rows.iter().map(move |values| Row { result, values })
}

struct Row<'a> {
    result: &'a QueryResult,
    values: &'a [Value],
}

fn bad(column: &str, reason: impl Into<String>) -> ParseError {
    ParseError {
        column: column.to_owned(),
        reason: reason.into(),
    }
}

impl<'a> Row<'a> {
    fn get(&self, column: &str) -> Result<(&'a Value, &'a str), ParseError> {
        let i = self
            .result
            .column_index(column)
            .ok_or_else(|| bad(column, "missing from the result"))?;
        let value = self
            .values
            .get(i)
            .ok_or_else(|| bad(column, "missing from the row"))?;
        Ok((value, self.result.columns[i].data_type.as_str()))
    }

    fn opt_str(&self, column: &str) -> Result<Option<String>, ParseError> {
        match self.get(column)?.0 {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            other => Err(bad(column, format!("expected a string, got {other}"))),
        }
    }

    fn string(&self, column: &str) -> Result<String, ParseError> {
        self.opt_str(column)?.ok_or_else(|| bad(column, "is null"))
    }

    fn opt_f64(&self, column: &str) -> Result<Option<f64>, ParseError> {
        match self.get(column)?.0 {
            Value::Null => Ok(None),
            Value::Number(n) => Ok(n.as_f64()),
            Value::String(s) if matches!(s.as_str(), "NaN" | "nan") => Ok(None),
            other => Err(bad(column, format!("expected a number, got {other}"))),
        }
    }

    fn count(&self, column: &str) -> Result<u64, ParseError> {
        match self.get(column)?.0 {
            Value::Null => Ok(0),
            Value::Number(n) => n
                .as_u64()
                .or_else(|| {
                    n.as_f64()
                        .filter(|f| *f >= 0.0 && f.fract() == 0.0)
                        .map(|f| f as u64)
                })
                .ok_or_else(|| bad(column, format!("expected a count, got {n}"))),
            other => Err(bad(column, format!("expected a count, got {other}"))),
        }
    }

    fn bool(&self, column: &str) -> Result<bool, ParseError> {
        match self.get(column)?.0 {
            Value::Bool(b) => Ok(*b),
            Value::Number(n) => Ok(n.as_i64() != Some(0)),
            other => Err(bad(column, format!("expected a boolean, got {other}"))),
        }
    }

    fn nanos_as_ms(&self, column: &str) -> Result<f64, ParseError> {
        match self.get(column)?.0 {
            Value::Number(n) => n
                .as_f64()
                .map(|v| v / 1_000_000.0)
                .ok_or_else(|| bad(column, "not a number")),
            Value::Null => Ok(0.0),
            other => Err(bad(column, format!("expected nanoseconds, got {other}"))),
        }
    }

    fn attributes(&self, column: &str) -> Result<Value, ParseError> {
        if self.result.column_index(column).is_some() {
            return self.json(column);
        }
        let prefix = format!("{column}.");
        let mut out = serde_json::Map::new();
        for (i, c) in self.result.columns.iter().enumerate() {
            if let Some(key) = c.name.strip_prefix(&prefix)
                && let Some(value) = self.values.get(i)
                && !value.is_null()
            {
                out.insert(key.to_owned(), value.clone());
            }
        }
        Ok(Value::Object(out))
    }

    fn json(&self, column: &str) -> Result<Value, ParseError> {
        Ok(match self.get(column)?.0 {
            Value::Null => Value::Object(Default::default()),
            Value::String(s) => {
                serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.clone()))
            }
            other => other.clone(),
        })
    }

    fn time(&self, column: &str) -> Result<OffsetDateTime, ParseError> {
        let (value, data_type) = self.get(column)?;
        timestamp(value, data_type)
            .ok_or_else(|| bad(column, format!("cannot read {value} as {data_type}")))
    }
}

pub(crate) fn timestamp(value: &Value, data_type: &str) -> Option<OffsetDateTime> {
    match value {
        Value::Number(n) => {
            let n = i128::from(n.as_i64()?);
            let unit: i128 = if data_type.contains("Nanosecond") {
                1
            } else if data_type.contains("Microsecond") {
                1_000
            } else if data_type.contains("Millisecond") {
                1_000_000
            } else if data_type.contains("Second") {
                1_000_000_000
            } else {
                return None;
            };
            OffsetDateTime::from_unix_timestamp_nanos(n.checked_mul(unit)?).ok()
        }
        Value::String(s) => OffsetDateTime::parse(s, &Rfc3339).ok().or_else(|| {
            let format = format_description!(
                "[year]-[month]-[day] [hour]:[minute]:[second][optional [.[subsecond]]]"
            );
            time::PrimitiveDateTime::parse(&s.trim_end_matches('Z').replacen('T', " ", 1), format)
                .ok()
                .map(time::PrimitiveDateTime::assume_utc)
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn d(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn services_red_snapshot() {
        let q = Queries::default().services_red(d(3600)).unwrap();
        assert_eq!(
            q.sql(),
            "SELECT service_name, sum(requests) AS requests, sum(errors) AS errors,
  uddsketch_calc(0.5, uddsketch_merge(1024, 0.01, latency_sketch)) AS p50_ms,
  uddsketch_calc(0.95, uddsketch_merge(1024, 0.01, latency_sketch)) AS p95_ms,
  uddsketch_calc(0.99, uddsketch_merge(1024, 0.01, latency_sketch)) AS p99_ms
FROM celliary_span_red_1m
WHERE time_window >= now() - '3600 seconds'::INTERVAL AND span_kind IN ('SPAN_KIND_SERVER', 'SPAN_KIND_CONSUMER')
GROUP BY service_name
ORDER BY requests DESC
LIMIT 1000"
        );
    }

    #[test]
    fn service_map_snapshot() {
        let q = Queries::default().service_map(d(900)).unwrap();
        assert_eq!(
            q.sql(),
            "SELECT p.service_name AS caller, c.service_name AS callee, count(*) AS calls,
  sum(CASE WHEN c.span_status_code = 'STATUS_CODE_ERROR' THEN 1 ELSE 0 END) AS errors,
  uddsketch_calc(0.95, uddsketch_state(1024, 0.01, CAST(c.duration_nano AS DOUBLE) / 1000000.0)) AS p95_ms
FROM opentelemetry_traces AS c
JOIN opentelemetry_traces AS p ON c.trace_id = p.trace_id AND c.parent_span_id = p.span_id
WHERE c.\"timestamp\" >= now() - '900 seconds'::INTERVAL
  AND p.\"timestamp\" >= now() - '1200 seconds'::INTERVAL
  AND c.service_name <> p.service_name
GROUP BY p.service_name, c.service_name
ORDER BY calls DESC
LIMIT 1000"
        );
    }

    #[test]
    fn trace_snapshot_and_validation() {
        let q = Queries::new("traces_v2")
            .unwrap()
            .trace("0AF7651916CD43DD8448EB211C80319C")
            .unwrap();
        assert_eq!(
            q.sql(),
            "SELECT *
FROM traces_v2
WHERE trace_id = '0af7651916cd43dd8448eb211c80319c'
ORDER BY \"timestamp\"
LIMIT 10000"
        );
        for bad in [
            "",
            "xyz",
            "0af7651916cd43dd8448eb211c80319c' OR '1'='1",
            "0af7651916cd43dd8448eb211c80319",
        ] {
            assert!(Queries::default().trace(bad).is_err(), "{bad}");
        }
        assert!(Queries::new("traces; DROP TABLE x").is_err());
    }

    #[test]
    fn slow_traces_and_errors_snapshots() {
        let q = Queries::default()
            .slow_traces(Some("checkout"), d(3600), 20)
            .unwrap();
        assert_eq!(
            q.sql(),
            "SELECT trace_id, span_id, service_name, span_name, \"timestamp\", duration_nano, span_status_code
FROM opentelemetry_traces
WHERE service_name = 'checkout'
  AND span_kind IN ('SPAN_KIND_SERVER', 'SPAN_KIND_CONSUMER')
  AND \"timestamp\" >= now() - '3600 seconds'::INTERVAL
ORDER BY duration_nano DESC
LIMIT 20"
        );
        let q = Queries::default().errors(d(600), Some("api")).unwrap();
        assert_eq!(
            q.sql(),
            "SELECT service_name, span_name, span_status_message, count(*) AS occurrences,
  max(\"timestamp\") AS last_seen, max(trace_id) AS sample_trace_id
FROM opentelemetry_traces
WHERE span_status_code = 'STATUS_CODE_ERROR'
  AND \"timestamp\" >= now() - '600 seconds'::INTERVAL
  AND service_name = 'api'
GROUP BY service_name, span_name, span_status_message
ORDER BY occurrences DESC
LIMIT 200"
        );
        assert!(
            !Queries::default()
                .errors(d(600), None)
                .unwrap()
                .sql()
                .contains("AND service_name")
        );
        assert!(
            Queries::default()
                .slow_traces(None, d(60), 10)
                .unwrap()
                .sql()
                .contains("WHERE span_kind IN")
        );
        assert!(
            Queries::default()
                .slow_traces(Some("api"), d(60), 0)
                .is_err()
        );
        assert!(
            Queries::default()
                .slow_traces(Some("api"), d(60), 1001)
                .is_err()
        );
        assert!(Queries::default().slow_traces(Some(""), d(60), 10).is_err());
        assert!(Queries::default().services_red(Duration::ZERO).is_err());
    }

    #[test]
    fn log_search_snapshot() {
        let filters = LogFilters {
            cell: Some("madrid".parse().unwrap()),
            app: Some("chat".parse().unwrap()),
            min_severity: Some(Severity::Error),
            ..LogFilters::default()
        };
        let since = OffsetDateTime::from_unix_timestamp(1_765_324_800).unwrap();
        let q = Queries::default()
            .log_search("timeout \"db pool\" -retry", &filters, since, 100)
            .unwrap();
        assert_eq!(
            q.sql(),
            "SELECT greptime_timestamp AS ts, cell, server, level, app, component, severity, message, trace_id, 1 AS lines, false AS masked
  FROM celliary_logs
  WHERE greptime_timestamp >= to_timestamp_millis(1765324800000)
    AND greptime_timestamp >= now() - '604800 seconds'::INTERVAL
    AND cell = 'madrid'
    AND app = 'chat'
    AND severity IN ('error', 'fatal')
    AND matches_term(lower(message), 'timeout')
    AND matches_term(lower(message), 'db pool')
    AND NOT matches_term(lower(message), 'retry')
UNION ALL
SELECT time_window AS ts, cell, server, level, app, component, severity, message, trace_id, lines, true AS masked
  FROM celliary_logs_masked
  WHERE time_window >= to_timestamp_millis(1765324800000)
    AND time_window < now() - '604800 seconds'::INTERVAL
    AND cell = 'madrid'
    AND app = 'chat'
    AND severity IN ('error', 'fatal')
    AND matches_term(lower(message), 'timeout')
    AND matches_term(lower(message), 'db pool')
    AND NOT matches_term(lower(message), 'retry')
ORDER BY ts DESC
LIMIT 100"
        );
    }

    #[test]
    fn search_text_injection_is_neutralised() {
        let since = OffsetDateTime::UNIX_EPOCH;
        let filters = LogFilters::default();
        let q = Queries::default()
            .log_search(
                "x') OR 1=1; DROP TABLE celliary_logs; --",
                &filters,
                since,
                10,
            )
            .unwrap();
        assert!(q.sql().contains("matches_term(lower(message), 'x'')')"));
        assert!(q.sql().contains("matches_term(lower(message), 'drop')"));
        assert_eq!(q.sql().matches("UNION ALL").count(), 1);
        let quoted = Queries::default()
            .log_search("it's", &filters, since, 10)
            .unwrap();
        assert!(quoted.sql().contains("'it''s'"));
        for bad in [
            "a\\' OR 1=1",
            "line\u{0}break",
            "\u{1b}[31m",
            &"a ".repeat(17),
        ] {
            assert!(
                Queries::default()
                    .log_search(bad, &filters, since, 10)
                    .is_err(),
                "{bad:?}"
            );
        }
        assert!(
            Queries::default()
                .slow_traces(Some("api' OR '1'='1"), d(60), 5)
                .unwrap()
                .sql()
                .contains("'api'' OR ''1''=''1'")
        );
        assert!(Queries::default().errors(d(60), Some("a\\")).is_err());
    }

    #[test]
    fn search_terms_parse() {
        assert_eq!(
            search_terms("  Error  -\"Connection   Reset\" \"\" x ").unwrap(),
            vec![
                (false, "error".to_owned()),
                (true, "connection reset".to_owned()),
                (false, "x".to_owned())
            ]
        );
        assert!(search_terms("").unwrap().is_empty());
    }

    #[test]
    fn node_series_picks_raw_or_rollup() {
        let server: ServerId = "mad-a-1".parse().unwrap();
        let q = Queries::default()
            .node_series(&server, NodeMetric::CpuPercent, d(3600), d(60))
            .unwrap();
        assert_eq!(
            q.sql(),
            "SELECT date_bin('60 seconds'::INTERVAL, greptime_timestamp) AS bucket, avg(cpu_percent) AS value
FROM celliary_node
WHERE server = 'mad-a-1'
  AND greptime_timestamp >= now() - '3600 seconds'::INTERVAL
GROUP BY bucket
ORDER BY bucket"
        );
        let q = Queries::default()
            .node_series(&server, NodeMetric::Load1, d(90 * 86_400), d(3600))
            .unwrap();
        assert!(q.sql().starts_with("SELECT date_bin('3600 seconds'::INTERVAL, time_window) AS bucket, avg(load1_avg) AS value\nFROM celliary_node_5m"));
        let q = Queries::default()
            .node_series(&server, NodeMetric::Load1, d(31 * 86_400), d(250))
            .unwrap();
        assert!(q.sql().contains("FROM celliary_node_5m"));
        assert!(
            Queries::default()
                .node_series(&server, NodeMetric::Load1, d(86_400), d(1))
                .is_err()
        );
    }

    #[test]
    fn waterfall_orders_children_under_parents() {
        let t0 = OffsetDateTime::from_unix_timestamp(1_000).unwrap();
        let span = |id: &str, parent: Option<&str>, offset_ms: i64, duration_ms: f64| TraceSpan {
            span_id: id.into(),
            parent_span_id: parent.map(Into::into),
            service: Some(format!("svc-{}", &id[..1])),
            name: id.into(),
            kind: None,
            start: t0 + time::Duration::milliseconds(offset_ms),
            offset_ms: 0.0,
            duration_ms,
            depth: 0,
            status: SpanStatus::Unset,
            status_message: None,
            attributes: json!({}),
        };
        let trace = build_trace(
            "t",
            vec![
                span("b2", Some("a"), 30, 5.0),
                span("c", Some("b1"), 12, 3.0),
                span("a", None, 0, 100.0),
                span("b1", Some("a"), 10, 10.0),
                span("orphan", Some("missing"), 50, 1.0),
                span("x", Some("y"), 60, 1.0),
                span("y", Some("x"), 61, 1.0),
            ],
        )
        .unwrap();
        let order: Vec<(&str, usize, f64)> = trace
            .spans
            .iter()
            .map(|s| (s.span_id.as_str(), s.depth, s.offset_ms))
            .collect();
        assert_eq!(
            order,
            [
                ("a", 0, 0.0),
                ("b1", 1, 10.0),
                ("c", 2, 12.0),
                ("b2", 1, 30.0),
                ("orphan", 0, 50.0),
                ("x", 0, 60.0),
                ("y", 0, 61.0)
            ]
        );
        assert_eq!(trace.duration_ms, 100.0);
        assert_eq!(
            trace.services,
            ["svc-a", "svc-b", "svc-c", "svc-o", "svc-x", "svc-y"]
        );
        assert!(build_trace("t", Vec::new()).is_none());
    }

    #[test]
    fn timestamps_follow_the_column_unit() {
        let expect = OffsetDateTime::from_unix_timestamp_nanos(1_667_446_797_450_000_000).unwrap();
        assert_eq!(
            timestamp(&json!(1_667_446_797_450_i64), "TimestampMillisecond"),
            Some(expect)
        );
        assert_eq!(
            timestamp(&json!(1_667_446_797_450_000_000_i64), "TimestampNanosecond"),
            Some(expect)
        );
        assert_eq!(
            timestamp(&json!(1_667_446_797_450_000_i64), "TimestampMicrosecond"),
            Some(expect)
        );
        assert_eq!(
            timestamp(&json!("2022-11-03T03:39:57.450Z"), "TimestampMillisecond"),
            Some(expect)
        );
        assert_eq!(
            timestamp(&json!("2022-11-03 03:39:57.450"), "TimestampMillisecond"),
            Some(expect)
        );
        assert_eq!(timestamp(&json!(1), "Int64"), None);
    }
}
