use crate::client::QueryResult;
use std::fmt;
use std::time::Duration;

pub(crate) const MAX_WINDOW: Duration = Duration::from_secs(400 * 86_400);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {field}: {reason}")]
pub struct InvalidInput {
    pub field: &'static str,
    pub reason: String,
}

pub(crate) fn invalid(field: &'static str, reason: impl Into<String>) -> InvalidInput {
    InvalidInput {
        field,
        reason: reason.into(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot read column {column:?}: {reason}")]
pub struct ParseError {
    pub column: String,
    pub reason: String,
}

pub fn sql_string(field: &'static str, value: &str) -> Result<String, InvalidInput> {
    if value.len() > 4096 {
        return Err(invalid(field, "longer than 4096 bytes"));
    }
    if value.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(invalid(
            field,
            "backslashes and control characters are not accepted",
        ));
    }
    Ok(format!("'{}'", value.replace('\'', "''")))
}

pub fn identifier(field: &'static str, value: &str) -> Result<String, InvalidInput> {
    let ok = !value.is_empty()
        && value.len() <= 64
        && value.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && value
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if ok {
        Ok(value.to_owned())
    } else {
        Err(invalid(
            field,
            format!(
                "{value:?} must be 1 to 64 characters of a-z, 0-9 and '_', not starting with a digit"
            ),
        ))
    }
}

pub(crate) fn window_secs(field: &'static str, window: Duration) -> Result<u64, InvalidInput> {
    if window < Duration::from_secs(1) || window > MAX_WINDOW {
        return Err(invalid(field, "must be between one second and 400 days"));
    }
    Ok(window.as_secs())
}

pub(crate) fn ago(secs: u64) -> String {
    format!("now() - '{secs} seconds'::INTERVAL")
}

pub(crate) fn interval(secs: u64) -> String {
    format!("'{secs} seconds'::INTERVAL")
}

type Parser<T> = Box<dyn Fn(&QueryResult) -> Result<T, ParseError> + Send + Sync>;

pub struct Query<T> {
    sql: String,
    parser: Parser<T>,
}

impl<T> Query<T> {
    pub(crate) fn new(
        sql: String,
        parser: impl Fn(&QueryResult) -> Result<T, ParseError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            sql,
            parser: Box::new(parser),
        }
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub fn parse(&self, result: &QueryResult) -> Result<T, ParseError> {
        (self.parser)(result)
    }
}

impl<T> fmt::Debug for Query<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Query")
            .field("sql", &self.sql)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_are_quoted_and_doubled() {
        assert_eq!(sql_string("t", "plain").unwrap(), "'plain'");
        assert_eq!(sql_string("t", "it's").unwrap(), "'it''s'");
        assert_eq!(
            sql_string("t", "x' OR '1'='1").unwrap(),
            "'x'' OR ''1''=''1'"
        );
        assert_eq!(
            sql_string("t", "'; DROP TABLE celliary_logs; --").unwrap(),
            "'''; DROP TABLE celliary_logs; --'"
        );
    }

    #[test]
    fn strings_with_escapes_or_controls_are_rejected() {
        for bad in ["a\\'", "\\", "a\nb", "a\0b", "a\u{7f}"] {
            assert!(sql_string("t", bad).is_err(), "{bad:?}");
        }
        assert!(sql_string("t", &"a".repeat(5000)).is_err());
    }

    #[test]
    fn identifiers_are_strict() {
        assert_eq!(
            identifier("t", "opentelemetry_traces").unwrap(),
            "opentelemetry_traces"
        );
        for bad in ["", "1abc", "Traces", "a-b", "a.b", "a\"b", "a b", "t;drop"] {
            assert!(identifier("t", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn windows_are_bounded() {
        assert!(window_secs("w", Duration::from_millis(500)).is_err());
        assert!(window_secs("w", Duration::from_secs(401 * 86_400)).is_err());
        assert_eq!(window_secs("w", Duration::from_secs(90)).unwrap(), 90);
    }
}
