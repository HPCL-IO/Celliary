use std::collections::BTreeMap;
use std::fmt::Write;

#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    F64(f64),
    I64(i64),
    U64(u64),
    Bool(bool),
    Str(String),
}

impl From<f64> for FieldValue {
    fn from(v: f64) -> Self {
        Self::F64(v)
    }
}

impl From<i64> for FieldValue {
    fn from(v: i64) -> Self {
        Self::I64(v)
    }
}

impl From<u64> for FieldValue {
    fn from(v: u64) -> Self {
        Self::U64(v)
    }
}

impl From<bool> for FieldValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<String> for FieldValue {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}

impl From<&str> for FieldValue {
    fn from(v: &str) -> Self {
        Self::Str(v.to_owned())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot encode line protocol {part} {value:?}: {reason}")]
pub struct LineError {
    pub part: &'static str,
    pub value: String,
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub measurement: String,
    pub tags: BTreeMap<String, String>,
    pub fields: BTreeMap<String, FieldValue>,
    pub ts_ms: i64,
}

impl Line {
    pub fn new(measurement: impl Into<String>, ts_ms: i64) -> Self {
        Self {
            measurement: measurement.into(),
            tags: BTreeMap::new(),
            fields: BTreeMap::new(),
            ts_ms,
        }
    }

    pub fn tag(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.tags.insert(key.into(), value.into());
        self
    }

    pub fn tag_opt(self, key: impl Into<String>, value: Option<impl Into<String>>) -> Self {
        match value {
            Some(v) => self.tag(key, v),
            None => self,
        }
    }

    pub fn field(mut self, key: impl Into<String>, value: impl Into<FieldValue>) -> Self {
        self.fields.insert(key.into(), value.into());
        self
    }

    pub fn field_opt(self, key: impl Into<String>, value: Option<impl Into<FieldValue>>) -> Self {
        match value {
            Some(v) => self.field(key, v),
            None => self,
        }
    }

    pub fn encode(&self, out: &mut String) -> Result<(), LineError> {
        if self.measurement.starts_with('#') {
            return Err(error(
                "measurement",
                &self.measurement,
                "a leading '#' marks a comment",
            ));
        }
        name(out, "measurement", &self.measurement, &[',', ' '])?;
        for (key, value) in &self.tags {
            if value.is_empty() {
                continue;
            }
            out.push(',');
            name(out, "tag key", key, &[',', '=', ' '])?;
            out.push('=');
            name(out, "tag value", value, &[',', '=', ' '])?;
        }
        if self.fields.is_empty() {
            return Err(error(
                "line",
                &self.measurement,
                "a line needs at least one field",
            ));
        }
        for (i, (key, value)) in self.fields.iter().enumerate() {
            out.push(if i == 0 { ' ' } else { ',' });
            name(out, "field key", key, &[',', '=', ' '])?;
            out.push('=');
            match value {
                FieldValue::F64(v) if !v.is_finite() => {
                    return Err(error(
                        "field value",
                        key,
                        "NaN and infinity are not representable",
                    ));
                }
                FieldValue::F64(v) => write!(out, "{v:?}").expect("writing to a String"),
                FieldValue::I64(v) => write!(out, "{v}i").expect("writing to a String"),
                FieldValue::U64(v) => write!(out, "{v}u").expect("writing to a String"),
                FieldValue::Bool(v) => out.push_str(if *v { "true" } else { "false" }),
                FieldValue::Str(v) => string_value(out, v),
            }
        }
        write!(out, " {}", self.ts_ms).expect("writing to a String");
        Ok(())
    }

    pub fn to_line_protocol(&self) -> Result<String, LineError> {
        let mut out = String::new();
        self.encode(&mut out)?;
        Ok(out)
    }
}

pub fn encode_lines(lines: &[Line]) -> Result<String, LineError> {
    let mut out = String::with_capacity(lines.len() * 128);
    for line in lines {
        line.encode(&mut out)?;
        out.push('\n');
    }
    Ok(out)
}

fn error(part: &'static str, value: &str, reason: &'static str) -> LineError {
    LineError {
        part,
        value: value.to_owned(),
        reason,
    }
}

fn name(out: &mut String, part: &'static str, s: &str, special: &[char]) -> Result<(), LineError> {
    if s.is_empty() {
        return Err(error(part, s, "must not be empty"));
    }
    if s.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(error(
            part,
            s,
            "backslashes and control characters are not representable",
        ));
    }
    for c in s.chars() {
        if special.contains(&c) {
            out.push('\\');
        }
        out.push(c);
    }
    Ok(())
}

fn string_value(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\\\n"),
            '\r' => out.push_str("\\\\r"),
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_types_in_key_order() {
        let line = Line::new("celliary_node", 1_765_324_800_123)
            .tag("server", "mad-a-1")
            .tag("cell", "madrid")
            .field("load1", 0.5)
            .field("count", 3_i64)
            .field("bytes", 7_u64)
            .field("up", true)
            .field("name", "box");
        assert_eq!(
            line.to_line_protocol().unwrap(),
            "celliary_node,cell=madrid,server=mad-a-1 bytes=7u,count=3i,load1=0.5,name=\"box\",up=true 1765324800123"
        );
    }

    #[test]
    fn floats_keep_a_float_form() {
        let line = Line::new("m", 0)
            .field("a", 1.0)
            .field("b", 1e300)
            .field("c", -0.25);
        assert_eq!(
            line.to_line_protocol().unwrap(),
            "m a=1.0,b=1e300,c=-0.25 0"
        );
    }

    #[test]
    fn escapes_special_characters() {
        let line = Line::new("my measure,x", 5)
            .tag("tag key=1", "a,b c=d")
            .field("field, key=", "say \"hi\" C:\\temp\nnext\rline");
        assert_eq!(
            line.to_line_protocol().unwrap(),
            "my\\ measure\\,x,tag\\ key\\=1=a\\,b\\ c\\=d field\\,\\ key\\==\"say \\\"hi\\\" C:\\\\temp\\\\nnext\\\\rline\" 5"
        );
    }

    #[test]
    fn empty_tag_values_are_omitted() {
        let line = Line::new("m", 1)
            .tag("a", "")
            .tag("b", "x")
            .field("v", 1_i64);
        assert_eq!(line.to_line_protocol().unwrap(), "m,b=x v=1i 1");
    }

    #[test]
    fn rejects_unrepresentable_input() {
        let cases = [
            Line::new("", 1).field("v", 1.0),
            Line::new("#comment", 1).field("v", 1.0),
            Line::new("m", 1),
            Line::new("m", 1).tag("k", "a\\").field("v", 1.0),
            Line::new("m", 1).tag("k", "a\nb").field("v", 1.0),
            Line::new("m", 1).tag("", "a").field("v", 1.0),
            Line::new("m", 1).field("v\t", 1.0),
            Line::new("m", 1).field("v", f64::NAN),
            Line::new("m", 1).field("v", f64::INFINITY),
        ];
        for line in cases {
            assert!(line.to_line_protocol().is_err(), "{line:?}");
        }
    }

    #[test]
    fn injection_cannot_start_a_new_line() {
        let line = Line::new("m", 1).field("msg", "x\" 1\nevil,host=a v=1 2");
        let encoded = encode_lines(&[line]).unwrap();
        assert_eq!(encoded.matches('\n').count(), 1);
        assert_eq!(encoded, "m msg=\"x\\\" 1\\\\nevil,host=a v=1 2\" 1\n");
    }
}
