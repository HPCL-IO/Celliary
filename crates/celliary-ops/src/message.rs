use celliary_core::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Alert,
    Resolved,
    Escalation,
    DrillAnnounce,
    DrillReport,
    Test,
}

impl Event {
    pub fn as_str(self) -> &'static str {
        match self {
            Event::Alert => "alert",
            Event::Resolved => "resolved",
            Event::Escalation => "escalation",
            Event::DrillAnnounce => "drill_announce",
            Event::DrillReport => "drill_report",
            Event::Test => "test",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub event: Event,
    pub id: String,
    pub comb: String,
    pub cell: Option<String>,
    pub server: Option<String>,
    pub severity: Option<Severity>,
    pub key: Option<String>,
    pub subject: String,
    pub text: String,
    pub at_ms: u64,
}

pub fn severity_label(s: Severity) -> &'static str {
    match s {
        Severity::Info => "INFO",
        Severity::Warning => "WARNING",
        Severity::Critical => "CRITICAL",
    }
}

pub fn utc(ms: u64) -> String {
    let fmt = time::macros::format_description!("[year]-[month]-[day] [hour]:[minute] UTC");
    time::OffsetDateTime::from_unix_timestamp((ms / 1000) as i64)
        .ok()
        .and_then(|t| t.format(&fmt).ok())
        .unwrap_or_else(|| format!("{ms} ms"))
}

fn comb_name(state: &CombState) -> String {
    state
        .comb
        .as_ref()
        .map(|c| c.name.clone())
        .unwrap_or_else(|| "comb".into())
}

fn place(alert: &Alert) -> String {
    match (&alert.cell, &alert.server) {
        (Some(c), Some(s)) => format!("{c}/{s}"),
        (Some(c), None) => c.to_string(),
        (None, Some(s)) => s.to_string(),
        (None, None) => "comb".into(),
    }
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn subject(comb: &str, line: &str) -> String {
    clip(&format!("[Celliary {comb}] {line}"), 140)
}

impl Message {
    fn for_alert(state: &CombState, alert: &Alert, event: Event, text: String, at_ms: u64) -> Self {
        let comb = comb_name(state);
        Self {
            event,
            id: alert.id.to_string(),
            subject: subject(&comb, &text),
            comb,
            cell: alert.cell.as_ref().map(|c| c.to_string()),
            server: alert.server.as_ref().map(|s| s.to_string()),
            severity: Some(alert.severity),
            key: Some(alert.key.clone()),
            text,
            at_ms,
        }
    }

    pub fn alert(state: &CombState, alert: &Alert, at_ms: u64) -> Self {
        let text = format!(
            "{} {}: {}",
            severity_label(alert.severity),
            place(alert),
            alert.text
        );
        Self::for_alert(state, alert, Event::Alert, text, at_ms)
    }

    pub fn resolved(state: &CombState, alert: &Alert, at_ms: u64) -> Self {
        let text = format!("RESOLVED {}: {}", place(alert), alert.text);
        Self::for_alert(state, alert, Event::Resolved, text, at_ms)
    }

    pub fn escalation(state: &CombState, alert: &Alert, at_ms: u64) -> Self {
        let minutes = at_ms.saturating_sub(alert.raised.wall_ms) / 60_000;
        let text = format!(
            "Celliary {}: a critical alert in {} has not been acknowledged for {minutes} minutes. {}",
            comb_name(state),
            place(alert),
            alert.text
        );
        Self::for_alert(state, alert, Event::Escalation, text, at_ms)
    }

    pub fn drill_announce(state: &CombState, drill: &Drill, at_ms: u64) -> Self {
        let text = format!(
            "Drill in {} at {}: {}. It runs only if everything is healthy then, and stops at the first unexpected error.",
            drill_cell(state, &drill.kind)
                .map(|c| c.to_string())
                .unwrap_or_else(|| "the comb".into()),
            utc(drill.at_ms),
            drill_label(&drill.kind)
        );
        Self::for_drill(state, drill, Event::DrillAnnounce, text, at_ms)
    }

    pub fn drill_report(state: &CombState, drill: &Drill, at_ms: u64) -> Self {
        let what = drill_label(&drill.kind);
        let text = match &drill.state {
            DrillState::Done { report } => format!("Drill finished ({what}): {report}"),
            DrillState::Skipped { reason } => format!("Drill skipped ({what}): {reason}"),
            DrillState::Stopped { reason } => format!("Drill stopped ({what}): {reason}"),
            DrillState::Scheduled => format!("Drill scheduled ({what})"),
            DrillState::Running => format!("Drill running ({what})"),
        };
        Self::for_drill(state, drill, Event::DrillReport, text, at_ms)
    }

    fn for_drill(state: &CombState, drill: &Drill, event: Event, text: String, at_ms: u64) -> Self {
        let comb = comb_name(state);
        Self {
            event,
            id: drill.id.to_string(),
            subject: subject(&comb, &text),
            comb,
            cell: drill_cell(state, &drill.kind).map(|c| c.to_string()),
            server: match &drill.kind {
                DrillKind::KillServer { server } => Some(server.to_string()),
                _ => None,
            },
            severity: None,
            key: None,
            text,
            at_ms,
        }
    }

    pub fn test(state: &CombState, server: &ServerId, channel: &AlertChannel, at_ms: u64) -> Self {
        let comb = comb_name(state);
        let text = format!(
            "Test message from Celliary {comb}: channel {} ({}) sent by server {server}.",
            channel.name, channel.id
        );
        Self {
            event: Event::Test,
            id: "test".into(),
            subject: subject(&comb, &text),
            comb,
            cell: state.servers.get(server).map(|s| s.cell.to_string()),
            server: Some(server.to_string()),
            severity: None,
            key: None,
            text,
            at_ms,
        }
    }

    pub fn json(&self, chat: Option<&str>) -> Value {
        let mut v = json!({
            "event": self.event,
            "id": self.id,
            "comb": self.comb,
            "cell": self.cell,
            "server": self.server,
            "severity": self.severity,
            "key": self.key,
            "subject": self.subject,
            "text": self.text,
            "at_ms": self.at_ms,
        });
        if let (Some(chat), Some(obj)) = (chat, v.as_object_mut()) {
            obj.insert("chat".into(), Value::String(chat.to_string()));
        }
        v
    }

    pub fn idempotency_key(&self, channel: &ObjectId) -> String {
        format!("{}:{}:{}", self.id, channel, self.event.as_str())
    }
}

pub fn drill_cell<'a>(state: &'a CombState, kind: &'a DrillKind) -> Option<&'a CellId> {
    match kind {
        DrillKind::KillServer { server } => state.servers.get(server).map(|s| &s.cell),
        DrillKind::CutSite { cell, .. } | DrillKind::CellFailover { cell, .. } => Some(cell),
    }
}

pub fn drill_label(kind: &DrillKind) -> String {
    match kind {
        DrillKind::KillServer { server } => format!("kill server {server}"),
        DrillKind::CutSite { cell, site } => format!("cut site {site} of {cell}"),
        DrillKind::CellFailover { cell, guardian } => {
            format!("fail {cell} over to {guardian} and back")
        }
    }
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_escaping() {
        assert_eq!(utc(1_765_000_000_000), "2025-12-06 05:46 UTC");
        assert_eq!(xml_escape("a<b & \"c\"\n"), "a&lt;b &amp; &quot;c&quot; ");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
    }
}
