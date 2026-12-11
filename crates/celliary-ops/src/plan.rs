use crate::config::AlertsConfig;
use crate::message::{Event, Message, drill_cell};
use celliary_cell::responsible_for;
use celliary_core::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Record {
    Alert {
        alert: ObjectId,
        event: Event,
        label: String,
    },
    Drill {
        drill: ObjectId,
        event: Event,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub channel: AlertChannel,
    pub to: Option<String>,
    pub message: Message,
    pub record: Record,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    pub jobs: Vec<Job>,
    pub problems: Vec<String>,
}

pub struct PlanInput<'a> {
    pub state: &'a CombState,
    pub cell: &'a CellId,
    pub unreachable: &'a [(CellId, Option<u64>)],
    pub now_ms: u64,
    pub cfg: &'a AlertsConfig,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attempts {
    pub ok: bool,
    pub failed: u32,
    pub last_ms: u64,
}

impl Attempts {
    pub fn due(&self, cfg: &AlertsConfig, now_ms: u64) -> bool {
        !self.ok
            && self.failed < cfg.max_attempts
            && (self.failed == 0 || now_ms.saturating_sub(self.last_ms) >= cfg.retry_ms)
    }

    fn add(&mut self, ok: bool, at_ms: u64) {
        if ok {
            self.ok = true;
        } else {
            self.failed += 1;
        }
        self.last_ms = self.last_ms.max(at_ms);
    }
}

pub fn delivery_event(detail: &str) -> &str {
    detail.split(':').next().unwrap_or("").trim()
}

pub fn detail_for(event: Event, label: &str, outcome: &str) -> String {
    if label.is_empty() {
        format!("{}: {outcome}", event.as_str())
    } else {
        format!("{} {label}: {outcome}", event.as_str())
    }
}

pub fn alert_attempts(alert: &Alert, channel: Option<&ObjectId>, event: Event) -> Attempts {
    let mut a = Attempts::default();
    for d in &alert.deliveries {
        let ev = delivery_event(&d.detail);
        let ev = ev.split_whitespace().next().unwrap_or("");
        if ev == event.as_str() && channel.is_none_or(|c| c == &d.channel) {
            a.add(d.ok, d.at.wall_ms);
        }
    }
    a
}

pub fn drill_note_prefix(drill: &ObjectId, event: Event, channel: &ObjectId) -> String {
    format!("ops: drill {drill} {} via {channel}: ", event.as_str())
}

pub fn drill_note(
    drill: &ObjectId,
    event: Event,
    channel: &ObjectId,
    ok: bool,
    detail: &str,
) -> String {
    format!(
        "{}{}: {detail}",
        drill_note_prefix(drill, event, channel),
        if ok { "ok" } else { "failed" }
    )
}

pub fn drill_attempts(
    state: &CombState,
    drill: &ObjectId,
    event: Event,
    channel: &ObjectId,
) -> Attempts {
    let prefix = drill_note_prefix(drill, event, channel);
    let mut a = Attempts::default();
    if let Some(d) = state.drills.get(drill) {
        for n in &d.notices {
            if n.event == event.as_str() && &n.channel == channel {
                a.add(n.ok, n.at.wall_ms);
            }
        }
    }
    for (at, author, text) in &state.notes {
        if !matches!(author, Author::Controller(_)) {
            continue;
        }
        if let Some(rest) = text.strip_prefix(&prefix) {
            a.add(rest.starts_with("ok"), at.wall_ms);
        }
    }
    a
}

pub fn alert_owner(
    state: &CombState,
    alert: &Alert,
    unreachable: &[(CellId, Option<u64>)],
    me: &CellId,
) -> bool {
    match &alert.cell {
        Some(c) if c == me => true,
        Some(c) => {
            unreachable.iter().any(|(u, _)| u == c)
                && responsible_for(state, c).as_ref() == Some(me)
        }
        None => state
            .cells
            .values()
            .find(|c| c.quarantined.is_none())
            .is_some_and(|c| &c.id == me),
    }
}

pub fn normal_channel(ch: &AlertChannel, severity: Severity) -> bool {
    ch.enabled
        && severity >= ch.min_severity
        && !(matches!(ch.kind, ChannelKind::Sms | ChannelKind::Call) && ch.target.trim().is_empty())
}

pub fn chat_channel(ch: &AlertChannel) -> bool {
    ch.enabled && matches!(ch.kind, ChannelKind::Messenger | ChannelKind::Telegram)
}

pub fn on_duty(state: &CombState, now_ms: u64) -> Vec<&DutyShift> {
    state
        .duty
        .iter()
        .filter(|s| s.from_ms <= now_ms && now_ms < s.to_ms)
        .collect()
}

pub fn escalation_channels(state: &CombState) -> Vec<&AlertChannel> {
    let mut calls: Vec<&AlertChannel> = state
        .channels
        .values()
        .filter(|c| c.enabled && c.kind == ChannelKind::Call)
        .collect();
    calls.extend(
        state
            .channels
            .values()
            .filter(|c| c.enabled && c.kind == ChannelKind::Sms),
    );
    calls
}

pub fn plan(input: &PlanInput) -> Plan {
    let mut out = Plan::default();
    let state = input.state;
    let now = input.now_ms;
    let cfg = input.cfg;
    for alert in state.alerts.values() {
        if !alert_owner(state, alert, input.unreachable, input.cell) {
            continue;
        }
        let fresh_raise = now.saturating_sub(alert.raised.wall_ms) <= cfg.max_age_ms;
        for ch in state
            .channels
            .values()
            .filter(|c| normal_channel(c, alert.severity))
        {
            let raised = alert_attempts(alert, Some(&ch.id), Event::Alert);
            match alert.resolved {
                None => {
                    if fresh_raise && raised.due(cfg, now) {
                        out.jobs.push(Job {
                            channel: ch.clone(),
                            to: None,
                            message: Message::alert(state, alert, now),
                            record: Record::Alert {
                                alert: alert.id.clone(),
                                event: Event::Alert,
                                label: String::new(),
                            },
                        });
                    }
                }
                Some(at) => {
                    let resolved = alert_attempts(alert, Some(&ch.id), Event::Resolved);
                    if raised.ok
                        && now.saturating_sub(at.wall_ms) <= cfg.max_age_ms
                        && resolved.due(cfg, now)
                    {
                        out.jobs.push(Job {
                            channel: ch.clone(),
                            to: None,
                            message: Message::resolved(state, alert, now),
                            record: Record::Alert {
                                alert: alert.id.clone(),
                                event: Event::Resolved,
                                label: String::new(),
                            },
                        });
                    }
                }
            }
        }
        escalate(input, alert, &mut out);
    }
    drills(input, &mut out);
    out
}

fn escalate(input: &PlanInput, alert: &Alert, out: &mut Plan) {
    let cfg = input.cfg;
    let now = input.now_ms;
    let age = now.saturating_sub(alert.raised.wall_ms);
    if alert.severity != Severity::Critical
        || alert.resolved.is_some()
        || alert.acked.is_some()
        || age < cfg.escalate_after_ms
        || age > cfg.max_age_ms + cfg.escalate_after_ms
    {
        return;
    }
    let tried = alert_attempts(alert, None, Event::Escalation);
    if !tried.due(cfg, now) {
        return;
    }
    let channels = escalation_channels(input.state);
    if channels.is_empty() {
        out.problems.push(format!(
            "alert {} needs escalation but no call or SMS channel is enabled",
            alert.id
        ));
        return;
    }
    let shifts: Vec<&DutyShift> = on_duty(input.state, now)
        .into_iter()
        .filter(|s| s.phone.as_deref().is_some_and(|p| !p.trim().is_empty()))
        .collect();
    if shifts.is_empty() {
        out.problems.push(format!(
            "alert {} needs escalation but no admin on duty has a phone number",
            alert.id
        ));
        return;
    }
    let ch = channels[tried.failed as usize % channels.len()];
    for shift in shifts {
        out.jobs.push(Job {
            channel: ch.clone(),
            to: shift.phone.clone(),
            message: Message::escalation(input.state, alert, now),
            record: Record::Alert {
                alert: alert.id.clone(),
                event: Event::Escalation,
                label: format!("to {}", shift.admin),
            },
        });
    }
}

fn drills(input: &PlanInput, out: &mut Plan) {
    let state = input.state;
    let cfg = input.cfg;
    let now = input.now_ms;
    let chats: Vec<&AlertChannel> = state
        .channels
        .values()
        .filter(|c| chat_channel(c))
        .collect();
    if chats.is_empty() {
        return;
    }
    for d in state.drills.values() {
        if drill_cell(state, &d.kind) != Some(input.cell) {
            continue;
        }
        let event = match &d.state {
            DrillState::Scheduled if d.at_ms.saturating_sub(now) <= cfg.drill_notice_ms => {
                Event::DrillAnnounce
            }
            DrillState::Done { .. } | DrillState::Skipped { .. } | DrillState::Stopped { .. }
                if now.saturating_sub(d.at_ms) <= cfg.drill_report_max_age_ms =>
            {
                Event::DrillReport
            }
            _ => continue,
        };
        for ch in &chats {
            if !drill_attempts(state, &d.id, event, &ch.id).due(cfg, now) {
                continue;
            }
            let message = match event {
                Event::DrillAnnounce => Message::drill_announce(state, d, now),
                _ => Message::drill_report(state, d, now),
            };
            out.jobs.push(Job {
                channel: (*ch).clone(),
                to: None,
                message,
                record: Record::Drill {
                    drill: d.id.clone(),
                    event,
                },
            });
        }
    }
}

pub fn record(job: &Job, result: &Result<String, String>) -> Action {
    let (ok, outcome) = match result {
        Ok(d) => (true, d.clone()),
        Err(e) => (false, e.clone()),
    };
    match &job.record {
        Record::Alert {
            alert,
            event,
            label,
        } => Action::AlertSent {
            alert: alert.clone(),
            channel: job.channel.id.clone(),
            ok,
            detail: detail_for(*event, label, &outcome),
        },
        Record::Drill { drill, event } => Action::DrillNotice {
            drill: drill.clone(),
            event: event.as_str().to_string(),
            channel: job.channel.id.clone(),
            ok,
            detail: outcome,
        },
    }
}
