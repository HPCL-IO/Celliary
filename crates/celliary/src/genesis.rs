use celliary_core::action::Draft;
use celliary_core::crypto::KeyPair;
use celliary_core::hlc::Hlc;
use celliary_core::writer::EntryWriter;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CombPlan {
    pub comb: String,
    pub name: String,
    #[serde(default = "owner")]
    pub owner: String,
    #[serde(default = "owner_name")]
    pub owner_name: String,
    #[serde(default)]
    pub owner_public_key: Option<String>,
    #[serde(default, rename = "cell")]
    pub cells: Vec<CellPlan>,
    #[serde(default, rename = "server")]
    pub servers: Vec<ServerPlan>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellPlan {
    pub id: String,
    pub name: String,
    pub zone: String,
    pub city: String,
    pub lat: f64,
    pub lon: f64,
    #[serde(default)]
    pub guardians: Vec<String>,
    #[serde(rename = "site")]
    pub sites: Vec<SitePlan>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePlan {
    pub id: String,
    pub city: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerPlan {
    pub id: String,
    pub cell: String,
    pub site: String,
    pub address: String,
    pub roles: Vec<String>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default = "os")]
    pub os: String,
    #[serde(default = "cpu")]
    pub cpu: u32,
    #[serde(default = "memory")]
    pub memory_mb: u64,
    #[serde(default = "disk")]
    pub disk_gb: u64,
}

fn owner() -> String {
    "owner".into()
}

fn owner_name() -> String {
    "Owner".into()
}

fn os() -> String {
    "debian-13".into()
}

fn cpu() -> u32 {
    4
}

fn memory() -> u64 {
    8_192
}

fn disk() -> u64 {
    100
}

pub fn role(name: &str) -> Result<Role, String> {
    Ok(match name {
        "voter" => Role::Voter,
        "worker" => Role::Worker,
        "entry" => Role::Entry,
        "spare" => Role::Spare,
        other => {
            return Err(format!(
                "unknown role {other:?}; use voter, worker, entry or spare"
            ));
        }
    })
}

fn id<T: std::str::FromStr>(what: &str, v: &str) -> Result<T, String> {
    v.parse::<T>().map_err(|_| {
        format!("{what} {v:?} is not a valid id: use a-z, 0-9 and '-', starting with a letter")
    })
}

pub struct Genesis {
    pub entries: Vec<Entry>,
    pub server_keys: BTreeMap<ServerId, KeyPair>,
}

pub fn build(plan: &CombPlan, root: &KeyPair, now_ms: u64) -> Result<Genesis, String> {
    let mut w = EntryWriter::genesis(root.clone());
    let mut entries: Vec<Entry> = Vec::new();
    let mut tick = now_ms;
    let mut push = |action: Action, entries: &mut Vec<Entry>| {
        tick += 1;
        let mut seen = celliary_core::entry::VersionVector::new();
        if let Some(last) = entries.last() {
            seen.insert(last.id.origin.clone(), last.id.seq);
        }
        entries.push(w.write(Hlc::new(tick, 0), Author::Root, seen, Draft::new(action)));
    };
    let comb: CombId = id("comb", &plan.comb)?;
    push(
        Action::CombInit {
            comb,
            name: plan.name.clone(),
            root_public: root.public_b64(),
        },
        &mut entries,
    );
    push(
        Action::AdminGrant {
            admin: id("admin", &plan.owner)?,
            name: plan.owner_name.clone(),
            role: AdminRole::Admin,
            scope: Scope::Comb,
            public_key: plan.owner_public_key.clone(),
            adapters: BTreeSet::from([
                AdapterKind::KeyFile,
                AdapterKind::Passkey,
                AdapterKind::HardwareKey,
                AdapterKind::Password,
                AdapterKind::Otp,
            ]),
        },
        &mut entries,
    );
    for c in &plan.cells {
        let cell: CellId = id("cell", &c.id)?;
        let guardians = c
            .guardians
            .iter()
            .map(|g| {
                id::<CellId>("guardian", g).map(|cell| Guardian {
                    cell,
                    mode: GuardianMode::Hot,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        push(
            Action::CellCreate {
                cell: cell.clone(),
                name: c.name.clone(),
                zone: id("zone", &c.zone)?,
                city: c.city.clone(),
                geo: GeoPoint::new(c.lat, c.lon),
                guardians,
                s3: S3Choice::Bundled,
            },
            &mut entries,
        );
        if c.sites.len() != 3 {
            return Err(format!(
                "cell {} needs three sites, it has {}",
                c.id,
                c.sites.len()
            ));
        }
        for s in &c.sites {
            push(
                Action::SiteCreate {
                    cell: cell.clone(),
                    site: id("site", &s.id)?,
                    name: s.id.clone(),
                    city: s.city.clone(),
                    geo: GeoPoint::new(s.lat, s.lon),
                },
                &mut entries,
            );
        }
    }
    let mut server_keys = BTreeMap::new();
    for s in &plan.servers {
        let server: ServerId = id("server", &s.id)?;
        let public_key = match &s.public_key {
            Some(k) => k.clone(),
            None => {
                let k = KeyPair::generate();
                let p = k.public_b64();
                server_keys.insert(server.clone(), k);
                p
            }
        };
        push(
            Action::ServerJoin {
                server,
                cell: id("cell", &s.cell)?,
                site: id("site", &s.site)?,
                address: s.address.clone(),
                roles: s.roles.iter().map(|r| role(r)).collect::<Result<_, _>>()?,
                public_key,
                os: s.os.clone(),
                cpu: s.cpu,
                memory_mb: s.memory_mb,
                disk_gb: s.disk_gb,
            },
            &mut entries,
        );
    }
    let state = CombState::replay(&entries);
    if let Some(r) = state.rejected.first() {
        return Err(format!(
            "the plan is inconsistent: {} ({})",
            r.reason, r.kind
        ));
    }
    for c in &plan.cells {
        let cell: CellId = id("cell", &c.id)?;
        let sites_with_voter: BTreeSet<_> = state
            .cell_servers(&cell)
            .filter(|s| s.has(Role::Voter))
            .map(|s| s.site.clone())
            .collect();
        if sites_with_voter.len() < 3 {
            return Err(format!(
                "cell {} needs a voter on each of its three sites",
                c.id
            ));
        }
    }
    Ok(Genesis {
        entries,
        server_keys,
    })
}

pub fn demo_plan(cells: usize, agent_port: u16) -> CombPlan {
    let all = [
        ("madrid", "Madrid", "eu", 40.42, -3.70),
        ("frankfurt", "Frankfurt", "eu", 50.11, 8.68),
        ("helsinki", "Helsinki", "eu", 60.17, 24.94),
        ("virginia", "Ashburn", "us", 39.04, -77.49),
        ("sao-paulo", "Sao Paulo", "sa", -23.55, -46.63),
        ("singapore", "Singapore", "ap", 1.35, 103.82),
    ];
    let mut plan = CombPlan {
        comb: "demo".into(),
        name: "Demo comb".into(),
        owner: owner(),
        owner_name: owner_name(),
        owner_public_key: None,
        cells: Vec::new(),
        servers: Vec::new(),
    };
    let n = cells.clamp(1, all.len());
    let mut port = agent_port;
    for (i, (id, city, zone, lat, lon)) in all.iter().take(n).enumerate() {
        let guardian = all[(i + 1) % n].0;
        let sites: Vec<SitePlan> = ["a", "b", "c"]
            .iter()
            .enumerate()
            .map(|(j, s)| SitePlan {
                id: format!("{id}-{s}"),
                city: city.to_string(),
                lat: lat + j as f64 * 0.04,
                lon: lon + j as f64 * 0.05,
            })
            .collect();
        for s in &sites {
            for (k, roles) in [(1, vec!["voter", "worker", "entry"]), (2, vec!["worker"])] {
                plan.servers.push(ServerPlan {
                    id: format!("{}-{k}", s.id),
                    cell: id.to_string(),
                    site: s.id.clone(),
                    address: format!("127.0.0.1:{port}"),
                    roles: roles.into_iter().map(String::from).collect(),
                    public_key: None,
                    os: os(),
                    cpu: 8,
                    memory_mb: 16_384,
                    disk_gb: 200,
                });
                port += 1;
            }
        }
        plan.cells.push(CellPlan {
            id: id.to_string(),
            name: city.to_string(),
            zone: zone.to_string(),
            city: city.to_string(),
            lat: *lat,
            lon: *lon,
            guardians: if n > 1 {
                vec![guardian.to_string()]
            } else {
                vec![]
            },
            sites,
        });
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_demo_plan_builds_a_consistent_genesis() {
        let root = KeyPair::generate();
        let plan = demo_plan(3, 17_400);
        let g = build(&plan, &root, 1_765_000_000_000).unwrap();
        let state = CombState::replay(&g.entries);
        assert!(state.rejected.is_empty());
        assert_eq!(state.cells.len(), 3);
        assert_eq!(state.servers.len(), 18);
        assert_eq!(g.server_keys.len(), 18);
        assert_eq!(
            state.cells[&CellId::new("madrid").unwrap()].guardians[0]
                .cell
                .as_str(),
            "frankfurt"
        );
        let text = toml::to_string_pretty(&plan).unwrap();
        assert_eq!(toml::from_str::<CombPlan>(&text).unwrap(), plan);
    }

    #[test]
    fn a_cell_without_three_voter_sites_is_refused() {
        let root = KeyPair::generate();
        let mut plan = demo_plan(1, 17_400);
        plan.servers.retain(|s| s.site != "madrid-c");
        assert!(
            build(&plan, &root, 1)
                .err()
                .unwrap()
                .contains("voter on each")
        );
        plan.servers[0].roles = vec!["boss".into()];
        assert!(
            build(&plan, &root, 1)
                .err()
                .unwrap()
                .contains("unknown role")
        );
    }
}
