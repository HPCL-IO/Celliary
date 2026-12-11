use celliary_core::{ProcessReport, ServerObservation};
use parking_lot::Mutex;
use sysinfo::{Disks, Networks, ProcessesToUpdate, System};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub observation: ServerObservation,
    pub net_in_bps: u64,
    pub net_out_bps: u64,
    pub top: Vec<ProcessReport>,
}

pub trait Probe: Send + Sync {
    fn sample(&self, now_ms: u64) -> Sample;
}

pub struct SysProbe {
    inner: Mutex<SysState>,
}

struct SysState {
    system: System,
    disks: Disks,
    networks: Networks,
    last_ms: u64,
}

impl SysProbe {
    pub fn new() -> Result<Self, String> {
        let mut system = System::new().map_err(|e| e.to_string())?;
        system.refresh_cpu_usage();
        system.refresh_memory();
        let disks = Disks::new_with_refreshed_list().map_err(|e| e.to_string())?;
        let networks = Networks::new_with_refreshed_list().map_err(|e| e.to_string())?;
        Ok(Self {
            inner: Mutex::new(SysState {
                system,
                disks,
                networks,
                last_ms: 0,
            }),
        })
    }
}

fn percent(used: u64, total: u64) -> u8 {
    if total == 0 {
        0
    } else {
        (used as f64 * 100.0 / total as f64)
            .round()
            .clamp(0.0, 100.0) as u8
    }
}

impl Probe for SysProbe {
    fn sample(&self, now_ms: u64) -> Sample {
        let mut s = self.inner.lock();
        s.system.refresh_cpu_usage();
        s.system.refresh_memory();
        s.system.refresh_processes(ProcessesToUpdate::All, true);
        s.disks.refresh(true);
        s.networks.refresh(true);
        let elapsed_s = if s.last_ms == 0 {
            0.0
        } else {
            now_ms.saturating_sub(s.last_ms) as f64 / 1000.0
        };
        s.last_ms = now_ms;
        let disk = s
            .disks
            .iter()
            .find(|d| d.mount_point() == std::path::Path::new("/"))
            .or_else(|| s.disks.iter().max_by_key(|d| d.total_space()))
            .map(|d| {
                percent(
                    d.total_space().saturating_sub(d.available_space()),
                    d.total_space(),
                )
            })
            .unwrap_or(0);
        let (rx, tx) = s.networks.iter().fold((0u64, 0u64), |(r, t), (_, n)| {
            (r + n.received(), t + n.transmitted())
        });
        let rate = |bytes: u64| {
            if elapsed_s > 0.0 {
                (bytes as f64 * 8.0 / elapsed_s) as u64
            } else {
                0
            }
        };
        let mut top: Vec<ProcessReport> = s
            .system
            .processes()
            .iter()
            .map(|(pid, p)| ProcessReport {
                pid: pid.as_u32(),
                name: p.name().to_string_lossy().into_owned(),
                cpu_percent: p.cpu_usage(),
                memory_mb: p.memory() / (1024 * 1024),
            })
            .collect();
        top.sort_by(|a, b| {
            b.cpu_percent
                .total_cmp(&a.cpu_percent)
                .then(b.memory_mb.cmp(&a.memory_mb))
        });
        top.truncate(10);
        Sample {
            observation: ServerObservation {
                up: true,
                clock_offset_ms: 0,
                cpu_percent: s.system.global_cpu_usage().round().clamp(0.0, 100.0) as u8,
                memory_percent: percent(s.system.used_memory(), s.system.total_memory()),
                disk_percent: disk,
            },
            net_in_bps: rate(rx),
            net_out_bps: rate(tx),
            top,
        }
    }
}

pub struct StaticProbe {
    pub sample: Mutex<Sample>,
}

impl StaticProbe {
    pub fn new(cpu: u8, memory: u8, disk: u8) -> Self {
        Self {
            sample: Mutex::new(Sample {
                observation: ServerObservation {
                    up: true,
                    clock_offset_ms: 0,
                    cpu_percent: cpu,
                    memory_percent: memory,
                    disk_percent: disk,
                },
                ..Sample::default()
            }),
        }
    }
}

impl Probe for StaticProbe {
    fn sample(&self, _now_ms: u64) -> Sample {
        self.sample.lock().clone()
    }
}
