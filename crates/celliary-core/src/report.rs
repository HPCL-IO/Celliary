use crate::id::*;
use crate::status::ServerObservation;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ClockState {
    #[default]
    Good,
    Repairing {
        step: String,
    },
    Failed {
        since_ms: u64,
    },
    GoodSince {
        since_ms: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ClockReport {
    pub offset_ms: i64,
    pub source: String,
    pub state: ClockState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InstanceReport {
    pub level: LevelId,
    pub app: AppId,
    pub component: String,
    pub instance: String,
    pub version: String,
    pub port: u16,
    pub healthy: bool,
    pub active: bool,
    pub cpu_percent: f32,
    pub memory_mb: u64,
    pub requests_per_s: f32,
    pub errors_per_s: f32,
    pub p95_ms: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProcessReport {
    pub pid: u32,
    pub name: String,
    pub cpu_percent: f32,
    pub memory_mb: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServiceReport {
    pub name: String,
    pub kind: String,
    pub healthy: bool,
    pub role: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerReport {
    pub server: ServerId,
    pub cell: CellId,
    pub at_ms: u64,
    pub version: String,
    pub observation: ServerObservation,
    pub net_in_bps: u64,
    pub net_out_bps: u64,
    pub seen: BTreeMap<ServerId, u64>,
    pub rtt_ms: BTreeMap<ServerId, f64>,
    pub cell_rtt_ms: BTreeMap<CellId, f64>,
    pub cell_clock_offsets_ms: BTreeMap<CellId, i64>,
    pub clock: ClockReport,
    pub instances: Vec<InstanceReport>,
    pub top: Vec<ProcessReport>,
    pub errors: Vec<String>,
    #[serde(default)]
    pub services: Vec<ServiceReport>,
    #[serde(default)]
    pub draining: bool,
}

impl ServerReport {
    pub fn empty(server: ServerId, cell: CellId, at_ms: u64) -> Self {
        Self {
            server,
            cell,
            at_ms,
            version: env!("CARGO_PKG_VERSION").to_string(),
            observation: ServerObservation {
                up: true,
                ..Default::default()
            },
            net_in_bps: 0,
            net_out_bps: 0,
            seen: BTreeMap::new(),
            rtt_ms: BTreeMap::new(),
            cell_rtt_ms: BTreeMap::new(),
            cell_clock_offsets_ms: BTreeMap::new(),
            clock: ClockReport::default(),
            instances: Vec::new(),
            top: Vec::new(),
            errors: Vec::new(),
            services: Vec::new(),
            draining: false,
        }
    }
}
