use crate::line::{Line, LineError, encode_lines};
use crate::sql::{InvalidInput, ParseError, Query, identifier, invalid, sql_string};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;
use time::OffsetDateTime;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Invalid(#[from] InvalidInput),
    #[error(transparent)]
    Line(#[from] LineError),
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error("request to GreptimeDB failed: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("GreptimeDB returned HTTP {status}{}: {message}", code.map(|c| format!(" (code {c})")).unwrap_or_default())]
    Status {
        status: u16,
        code: Option<i64>,
        message: String,
    },
    #[error("unexpected GreptimeDB response: {0}")]
    Decode(String),
}

#[derive(Clone, PartialEq, Eq)]
pub struct BasicAuth {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for BasicAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BasicAuth")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub data_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct QueryResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    pub affected_rows: Option<u64>,
    pub execution_time_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PromSeries {
    pub labels: BTreeMap<String, String>,
    pub points: Vec<(i64, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchemaReport {
    pub statements: usize,
    pub traces: bool,
}

#[derive(Debug, Clone)]
pub struct GreptimeClient {
    http: reqwest::Client,
    base: String,
    database: String,
    auth: Option<BasicAuth>,
}

impl GreptimeClient {
    pub fn new(base_url: &str, database: &str, auth: Option<BasicAuth>) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .build()?;
        Self::with_http(http, base_url, database, auth)
    }

    pub fn with_http(
        http: reqwest::Client,
        base_url: &str,
        database: &str,
        auth: Option<BasicAuth>,
    ) -> Result<Self, Error> {
        Ok(Self {
            http,
            base: base_url_checked(base_url)?,
            database: identifier("database", database)?,
            auth,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub fn database(&self) -> &str {
        &self.database
    }

    pub fn otlp_traces_url(&self) -> String {
        format!("{}/v1/otlp/v1/traces", self.base)
    }

    pub fn prometheus_remote_write_url(&self) -> String {
        format!("{}/v1/prometheus/write?db={}", self.base, self.database)
    }

    pub fn jaeger_url(&self) -> String {
        format!("{}/v1/jaeger", self.base)
    }

    pub async fn sql(&self, sql: &str) -> Result<QueryResult, Error> {
        self.sql_in(&self.database, sql).await
    }

    pub async fn run<T>(&self, query: &Query<T>) -> Result<T, Error> {
        let result = self.sql(query.sql()).await?;
        Ok(query.parse(&result)?)
    }

    pub async fn execute_all(&self, statements: &[String]) -> Result<(), Error> {
        for statement in statements {
            self.sql(statement).await?;
        }
        Ok(())
    }

    pub async fn ensure_database(&self) -> Result<(), Error> {
        self.sql_in(
            "public",
            &format!("CREATE DATABASE IF NOT EXISTS {}", self.database),
        )
        .await
        .map(drop)
    }

    pub async fn table_exists(&self, table: &str) -> Result<bool, Error> {
        let sql = format!(
            "SELECT table_name FROM information_schema.tables WHERE table_schema = {} AND table_name = {}",
            sql_string("database", &self.database)?,
            sql_string("table", &identifier("table", table)?)?,
        );
        Ok(!self.sql(&sql).await?.rows.is_empty())
    }

    pub async fn apply_schema(&self, queries: &crate::Queries) -> Result<SchemaReport, Error> {
        let own = crate::schema_statements();
        self.execute_all(&own).await?;
        if !self.table_exists(queries.trace_table()).await? {
            return Ok(SchemaReport {
                statements: own.len(),
                traces: false,
            });
        }
        let traces = queries.trace_schema_statements();
        self.execute_all(&traces).await?;
        Ok(SchemaReport {
            statements: own.len() + traces.len(),
            traces: true,
        })
    }

    pub async fn write_lines(&self, lines: &[Line]) -> Result<(), Error> {
        if lines.is_empty() {
            return Ok(());
        }
        let body = encode_lines(lines)?;
        let mut request = self
            .http
            .post(format!("{}/v1/influxdb/api/v2/write", self.base))
            .query(&[("bucket", self.database.as_str()), ("precision", "ms")])
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(body);
        if let Some(auth) = &self.auth {
            let mut value =
                HeaderValue::from_str(&format!("token {}:{}", auth.username, auth.password))
                    .map_err(|_| {
                        invalid(
                            "credentials",
                            "must be visible ASCII to be sent in a header",
                        )
                    })?;
            value.set_sensitive(true);
            request = request.header(AUTHORIZATION, value);
        }
        send(request).await.map(drop)
    }

    pub async fn promql_range(
        &self,
        query: &str,
        start: OffsetDateTime,
        end: OffsetDateTime,
        step: Duration,
    ) -> Result<Vec<PromSeries>, Error> {
        if query.trim().is_empty() {
            return Err(invalid("query", "must not be empty").into());
        }
        if end < start {
            return Err(invalid("range", "end is before start").into());
        }
        if step < Duration::from_millis(1) {
            return Err(invalid("step", "must be at least one millisecond").into());
        }
        let points = (end - start).as_seconds_f64() / step.as_secs_f64();
        if points > 11_000.0 {
            return Err(invalid(
                "step",
                "too small for the range: more than 11000 points per series",
            )
            .into());
        }
        let form = [
            ("query", query.to_owned()),
            ("start", unix_seconds(start)),
            ("end", unix_seconds(end)),
            ("step", format!("{}", step.as_secs_f64())),
        ];
        let request = self
            .authed(
                self.http
                    .post(format!("{}/v1/prometheus/api/v1/query_range", self.base)),
            )
            .query(&[("db", self.database.as_str())])
            .form(&form);
        PromSeries::from_response(&send(request).await?)
    }

    pub async fn health(&self) -> Result<(), Error> {
        send(self.authed(self.http.get(format!("{}/health", self.base))))
            .await
            .map(drop)
    }

    async fn sql_in(&self, database: &str, sql: &str) -> Result<QueryResult, Error> {
        let request = self
            .authed(self.http.post(format!("{}/v1/sql", self.base)))
            .query(&[("db", database)])
            .form(&[("sql", sql)]);
        QueryResult::from_response(&send(request).await?)
    }

    fn authed(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.auth {
            Some(auth) => request.basic_auth(&auth.username, Some(&auth.password)),
            None => request,
        }
    }
}

impl QueryResult {
    pub fn from_response(body: &str) -> Result<Self, Error> {
        let json: Value =
            serde_json::from_str(body).map_err(|e| Error::Decode(format!("not JSON: {e}")))?;
        if let Some(message) = json.get("error").and_then(Value::as_str) {
            return Err(Error::Status {
                status: 200,
                code: json.get("code").and_then(Value::as_i64),
                message: message.to_owned(),
            });
        }
        let outputs = json
            .get("output")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Decode("missing \"output\" array".into()))?;
        let mut result = QueryResult {
            execution_time_ms: json.get("execution_time_ms").and_then(Value::as_u64),
            ..QueryResult::default()
        };
        for output in outputs {
            if let Some(n) = output.get("affectedrows").and_then(Value::as_u64) {
                result.affected_rows = Some(result.affected_rows.unwrap_or(0) + n);
            }
            if let Some(records) = output.get("records").filter(|_| result.columns.is_empty()) {
                let schema = records
                    .pointer("/schema/column_schemas")
                    .cloned()
                    .ok_or_else(|| Error::Decode("records without schema.column_schemas".into()))?;
                result.columns = serde_json::from_value(schema)
                    .map_err(|e| Error::Decode(format!("bad column_schemas: {e}")))?;
                result.rows = match records.get("rows") {
                    Some(rows) => serde_json::from_value(rows.clone())
                        .map_err(|e| Error::Decode(format!("bad rows: {e}")))?,
                    None => Vec::new(),
                };
                if let Some(bad) = result.rows.iter().find(|r| r.len() != result.columns.len()) {
                    return Err(Error::Decode(format!(
                        "row has {} values for {} columns",
                        bad.len(),
                        result.columns.len()
                    )));
                }
            }
        }
        Ok(result)
    }

    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }
}

impl PromSeries {
    pub fn from_response(body: &str) -> Result<Vec<Self>, Error> {
        let json: Value =
            serde_json::from_str(body).map_err(|e| Error::Decode(format!("not JSON: {e}")))?;
        if json.get("status").and_then(Value::as_str) != Some("success") {
            return Err(Error::Status {
                status: 200,
                code: None,
                message: json
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("PromQL query failed")
                    .to_owned(),
            });
        }
        let data = json
            .get("data")
            .ok_or_else(|| Error::Decode("missing \"data\"".into()))?;
        let kind = data
            .get("resultType")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind != "matrix" {
            return Err(Error::Decode(format!(
                "expected a matrix result, got {kind:?}"
            )));
        }
        let decode = |e: &str| Error::Decode(format!("bad matrix: {e}"));
        let series = data
            .get("result")
            .and_then(Value::as_array)
            .ok_or_else(|| decode("missing result"))?;
        series
            .iter()
            .map(|s| {
                let labels = match s.get("metric") {
                    Some(m) => {
                        serde_json::from_value(m.clone()).map_err(|e| decode(&e.to_string()))?
                    }
                    None => BTreeMap::new(),
                };
                let points = s
                    .get("values")
                    .and_then(Value::as_array)
                    .ok_or_else(|| decode("series without values"))?
                    .iter()
                    .map(|p| {
                        let ts = p
                            .get(0)
                            .and_then(Value::as_f64)
                            .ok_or_else(|| decode("bad timestamp"))?;
                        let value = p
                            .get(1)
                            .and_then(Value::as_str)
                            .and_then(|v| v.parse::<f64>().ok())
                            .ok_or_else(|| decode("bad sample value"))?;
                        Ok(((ts * 1000.0).round() as i64, value))
                    })
                    .collect::<Result<_, Error>>()?;
                Ok(PromSeries { labels, points })
            })
            .collect()
    }
}

pub(crate) fn base_url_checked(base_url: &str) -> Result<String, InvalidInput> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let url = Url::parse(trimmed).map_err(|e| invalid("base url", e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(invalid(
            "base url",
            "must be an http or https URL with a host",
        ));
    }
    if url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid(
            "base url",
            "must not carry credentials, a query or a fragment",
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn unix_seconds(t: OffsetDateTime) -> String {
    format!(
        "{:.3}",
        (t.unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    )
}

async fn send(request: RequestBuilder) -> Result<String, Error> {
    let response = request.send().await?;
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.text().await?;
    if status.is_success() {
        Ok(body)
    } else {
        Err(status_error(status, &headers, &body))
    }
}

pub(crate) fn status_error(status: StatusCode, headers: &HeaderMap, body: &str) -> Error {
    let json = serde_json::from_str::<Value>(body).ok();
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let message = json
        .as_ref()
        .and_then(|j| j.get("error").or_else(|| j.get("message")))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| header("x-greptime-err-msg").map(str::to_owned))
        .unwrap_or_else(|| {
            let text = body.trim();
            if text.is_empty() {
                status.canonical_reason().unwrap_or("no message").to_owned()
            } else {
                text.chars().take(512).collect()
            }
        });
    let code = json
        .as_ref()
        .and_then(|j| j.get("code"))
        .and_then(Value::as_i64)
        .or_else(|| header("x-greptime-err-code").and_then(|c| c.parse().ok()));
    Error::Status {
        status: status.as_u16(),
        code,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_urls_are_checked() {
        assert_eq!(
            base_url_checked("http://greptime:4000/").unwrap(),
            "http://greptime:4000"
        );
        assert_eq!(
            base_url_checked("https://obs.example/db").unwrap(),
            "https://obs.example/db"
        );
        for bad in [
            "greptime:4000",
            "ftp://x",
            "http://u:p@x:4000",
            "http://x:4000/?a=b",
            "http://x#f",
        ] {
            assert!(base_url_checked(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn database_names_cannot_inject() {
        assert!(GreptimeClient::new("http://localhost:4000", "public&db=other", None).is_err());
        assert!(
            GreptimeClient::new("http://localhost:4000", "x; DROP DATABASE public", None).is_err()
        );
        let client = GreptimeClient::new("http://localhost:4000/", "celliary", None).unwrap();
        assert_eq!(
            client.prometheus_remote_write_url(),
            "http://localhost:4000/v1/prometheus/write?db=celliary"
        );
        assert_eq!(
            client.otlp_traces_url(),
            "http://localhost:4000/v1/otlp/v1/traces"
        );
        assert_eq!(client.jaeger_url(), "http://localhost:4000/v1/jaeger");
    }

    #[test]
    fn credentials_are_redacted_in_debug() {
        let auth = BasicAuth {
            username: "celliary".into(),
            password: "s3cret".into(),
        };
        assert!(!format!("{auth:?}").contains("s3cret"));
    }

    #[test]
    fn unix_seconds_keep_milliseconds() {
        let t = OffsetDateTime::from_unix_timestamp_nanos(1_765_324_800_123_456_789).unwrap();
        assert_eq!(unix_seconds(t), "1765324800.123");
        let before = OffsetDateTime::from_unix_timestamp_nanos(-1_500_000_000).unwrap();
        assert_eq!(unix_seconds(before), "-1.500");
    }

    #[test]
    fn status_errors_prefer_the_json_message() {
        let mut headers = HeaderMap::new();
        headers.insert("x-greptime-err-code", HeaderValue::from_static("4001"));
        headers.insert(
            "x-greptime-err-msg",
            HeaderValue::from_static("from header"),
        );
        let err = status_error(
            StatusCode::BAD_REQUEST,
            &headers,
            r#"{"code":1004,"error":"Invalid SQL","execution_time_ms":0}"#,
        );
        assert_eq!(
            err.to_string(),
            "GreptimeDB returned HTTP 400 (code 1004): Invalid SQL"
        );
        let err = status_error(StatusCode::NOT_FOUND, &headers, "");
        assert_eq!(
            err.to_string(),
            "GreptimeDB returned HTTP 404 (code 4001): from header"
        );
        let err = status_error(StatusCode::BAD_GATEWAY, &HeaderMap::new(), "");
        assert_eq!(err.to_string(), "GreptimeDB returned HTTP 502: Bad Gateway");
    }
}
