use crate::names::{PublicDomain, domain_cells, entry_servers, public_domains};
use celliary_cell::Placement;
use celliary_core::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::time::Duration;

pub const ZONES_KEY: &str = "secrets.dns_zones";
pub const DNS_UNIT: &str = "celliary-secrets-dns";
pub const TTL: u32 = 60;
pub const STALE_MS: u64 = 30_000;
pub const CLOUDFLARE: &str = "cloudflare";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub content: String,
    pub ttl: u32,
}

impl Record {
    pub fn new(name: &str, kind: &str, content: &str) -> Self {
        Self {
            name: name.trim_end_matches('.').to_ascii_lowercase(),
            kind: kind.to_string(),
            content: content.to_string(),
            ttl: TTL,
        }
    }
}

pub fn address_record(name: &str, ip: IpAddr) -> Record {
    match ip {
        IpAddr::V4(v4) => Record::new(name, "A", &v4.to_string()),
        IpAddr::V6(v6) => Record::new(name, "AAAA", &v6.to_string()),
    }
}

pub fn entry_ips(state: &CombState, cells: &BTreeSet<CellId>) -> Vec<IpAddr> {
    entry_ips_without(state, cells, &BTreeSet::new())
}

fn entry_ips_without(
    state: &CombState,
    cells: &BTreeSet<CellId>,
    down: &BTreeSet<ServerId>,
) -> Vec<IpAddr> {
    let mut ips: BTreeSet<IpAddr> = BTreeSet::new();
    for cell in cells {
        for s in entry_servers(state, cell) {
            if down.contains(&s.id) {
                continue;
            }
            if let Ok(ip) = s.address.parse::<IpAddr>() {
                ips.insert(ip);
            }
        }
    }
    ips.into_iter().collect()
}

pub fn down_entries(
    state: &CombState,
    reports: &BTreeMap<ServerId, ServerReport>,
    unreachable: &[(CellId, Option<u64>)],
    now_ms: u64,
) -> BTreeSet<ServerId> {
    state
        .servers
        .values()
        .filter(|s| s.has(Role::Entry) && s.state == ServerState::Active)
        .filter(|s| {
            unreachable.iter().any(|(c, _)| c == &s.cell)
                || reports
                    .get(&s.id)
                    .is_some_and(|r| now_ms.saturating_sub(r.at_ms) > STALE_MS)
        })
        .map(|s| s.id.clone())
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub records: Vec<Record>,
    pub missing: Vec<String>,
    #[serde(default)]
    pub left_out: Vec<ServerId>,
}

pub fn plan(state: &CombState, placement: &Placement) -> Plan {
    plan_for(state, placement, &public_domains(state), &BTreeSet::new())
}

pub fn live_plan(state: &CombState, placement: &Placement, down: &BTreeSet<ServerId>) -> Plan {
    plan_for(state, placement, &public_domains(state), down)
}

pub fn plan_for(
    state: &CombState,
    placement: &Placement,
    domains: &[PublicDomain],
    down: &BTreeSet<ServerId>,
) -> Plan {
    let mut out = Plan::default();
    let mut left_out: BTreeSet<ServerId> = BTreeSet::new();
    for (domain, cells) in domain_cells(state, placement, domains) {
        let all = entry_ips(state, &cells);
        if all.is_empty() {
            out.missing.push(domain.clone());
            continue;
        }
        let up = entry_ips_without(state, &cells, down);
        let ips = if up.is_empty() {
            all
        } else {
            for cell in &cells {
                left_out.extend(
                    entry_servers(state, cell)
                        .into_iter()
                        .map(|s| s.id)
                        .filter(|id| down.contains(id)),
                );
            }
            up
        };
        out.records
            .extend(ips.into_iter().map(|ip| address_record(&domain, ip)));
    }
    out.records.sort();
    out.records.dedup();
    out.left_out = left_out.into_iter().collect();
    out
}

pub fn configured_zones(state: &CombState) -> Vec<String> {
    state
        .settings
        .get(ZONES_KEY)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|z| z.trim_end_matches('.').to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

pub fn zone_of(name: &str, zones: &[String]) -> String {
    let name = name.trim_start_matches("*.").to_ascii_lowercase();
    if let Some(z) = zones
        .iter()
        .filter(|z| name == **z || name.ends_with(&format!(".{z}")))
        .max_by_key(|z| z.len())
    {
        return z.clone();
    }
    let labels: Vec<&str> = name.split('.').collect();
    labels[labels.len().saturating_sub(2)..].join(".")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    pub name: String,
    pub text: String,
}

fn quote_txt(v: &str) -> String {
    format!(
        "\"{}\"",
        v.chars()
            .filter(|c| c.is_ascii_graphic() || *c == ' ')
            .map(|c| if c == '"' || c == '\\' { '_' } else { c })
            .collect::<String>()
    )
}

pub fn zones(
    records: &[Record],
    nameservers: &[IpAddr],
    configured: &[String],
    serial: u32,
) -> Vec<Zone> {
    let mut by_zone: BTreeMap<String, Vec<&Record>> = BTreeMap::new();
    for r in records {
        by_zone
            .entry(zone_of(&r.name, configured))
            .or_default()
            .push(r);
    }
    by_zone
        .into_iter()
        .map(|(zone, list)| {
            let mut text = format!(
                "$ORIGIN {zone}.\n$TTL {TTL}\n{zone}. {TTL} IN SOA ns1.{zone}. hostmaster.{zone}. {serial} 3600 600 604800 {TTL}\n"
            );
            for (i, ip) in nameservers.iter().enumerate() {
                text.push_str(&format!("{zone}. {TTL} IN NS ns{}.{zone}.\n", i + 1));
                let kind = if ip.is_ipv4() { "A" } else { "AAAA" };
                text.push_str(&format!("ns{}.{zone}. {TTL} IN {kind} {ip}\n", i + 1));
            }
            for r in list {
                let content = if r.kind == "TXT" {
                    quote_txt(&r.content)
                } else {
                    r.content.clone()
                };
                text.push_str(&format!(
                    "{}. {} IN {} {}\n",
                    r.name, r.ttl, r.kind, content
                ));
            }
            Zone { name: zone, text }
        })
        .collect()
}

pub fn zone_file(zone: &str) -> String {
    format!("{zone}.zone")
}

pub fn hickory_toml(zones: &[Zone], port: u16, dir: &str) -> String {
    let mut out =
        format!("listen_addrs_ipv4 = [\"0.0.0.0\"]\nlisten_port = {port}\ndirectory = \"{dir}\"\n");
    for z in zones {
        out.push_str(&format!(
            "\n[[zones]]\nzone = \"{}\"\nzone_type = \"Primary\"\nfile = \"{}\"\n",
            z.name,
            zone_file(&z.name)
        ));
    }
    out
}

pub fn dns_unit(image: &str, dir: &std::path::Path, stamp: &str) -> String {
    let d = dir.display();
    format!(
        "[Unit]\nDescription=Celliary DNS\nAfter=network-online.target\n\n[Container]\nImage={image}\nContainerName={DNS_UNIT}\nNetwork=host\nUser=0\nVolume={d}:/etc/celliary-dns:Z,ro\nExec=-c /etc/celliary-dns/named.toml\nLabel=celliary.system={duty}\nLabel=celliary.unit=dns\nLabel=celliary.config={stamp}\n\n[Service]\nRestart=always\n\n[Install]\nWantedBy=multi-user.target\n",
        duty = crate::store::DUTY
    )
}

pub struct Cloudflare {
    base: String,
    token: String,
    http: reqwest::Client,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct CfRecord {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub name: String,
    pub content: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sync {
    pub created: Vec<Record>,
    pub deleted: Vec<Record>,
    pub errors: Vec<String>,
}

impl Cloudflare {
    pub fn new(base: &str, token: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
        }
    }

    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<reqwest::Url, String> {
        let mut url = reqwest::Url::parse(&format!("{}/{path}", self.base))
            .map_err(|e| format!("bad Cloudflare address: {e}"))?;
        url.query_pairs_mut().extend_pairs(query);
        Ok(url)
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value, String> {
        let rsp = req
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| format!("Cloudflare: {e}"))?;
        let status = rsp.status();
        let body: Value = rsp
            .json()
            .await
            .map_err(|e| format!("Cloudflare answered {status} without JSON: {e}"))?;
        if !status.is_success() || body.get("success") != Some(&Value::Bool(true)) {
            let errors = body
                .get("errors")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|e| {
                            e.get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("error")
                                .to_string()
                        })
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            return Err(format!("Cloudflare answered {status}: {errors}"));
        }
        Ok(body.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn zone_id(&self, name: &str) -> Result<(String, String), String> {
        let labels: Vec<&str> = name.trim_start_matches("*.").split('.').collect();
        for i in 0..labels.len().saturating_sub(1) {
            let candidate = labels[i..].join(".");
            let url = self.url("zones", &[("name", candidate.as_str())])?;
            let found = self.send(self.http.get(url)).await?;
            if let Some(id) = found
                .as_array()
                .and_then(|a| a.first())
                .and_then(|z| z.get("id"))
                .and_then(Value::as_str)
            {
                return Ok((id.to_string(), candidate));
            }
        }
        Err(format!("no Cloudflare zone holds {name}"))
    }

    pub async fn records(&self, zone: &str, name: &str) -> Result<Vec<CfRecord>, String> {
        let url = self.url(
            &format!("zones/{zone}/dns_records"),
            &[("name", name), ("per_page", "100")],
        )?;
        let found = self.send(self.http.get(url)).await?;
        serde_json::from_value(found).map_err(|e| format!("Cloudflare records: {e}"))
    }

    pub async fn create(&self, zone: &str, r: &Record) -> Result<(), String> {
        self.send(
            self.http
                .post(format!("{}/zones/{zone}/dns_records", self.base))
                .json(&json!({
                    "type": r.kind,
                    "name": r.name,
                    "content": r.content,
                    "ttl": r.ttl,
                    "proxied": false,
                })),
        )
        .await
        .map(|_| ())
    }

    pub async fn delete(&self, zone: &str, id: &str) -> Result<(), String> {
        self.send(
            self.http
                .delete(format!("{}/zones/{zone}/dns_records/{id}", self.base)),
        )
        .await
        .map(|_| ())
    }

    pub async fn sync_name(&self, name: &str, kinds: &[&str], wanted: &[Record]) -> Sync {
        let mut out = Sync::default();
        let zone = match self.zone_id(name).await {
            Ok((id, _)) => id,
            Err(e) => {
                out.errors.push(e);
                return out;
            }
        };
        let existing = match self.records(&zone, name).await {
            Ok(r) => r,
            Err(e) => {
                out.errors.push(e);
                return out;
            }
        };
        let existing: Vec<CfRecord> = existing
            .into_iter()
            .filter(|r| kinds.contains(&r.kind.as_str()) && r.name.eq_ignore_ascii_case(name))
            .collect();
        for w in wanted {
            if !existing
                .iter()
                .any(|e| e.kind == w.kind && e.content == w.content)
            {
                match self.create(&zone, w).await {
                    Ok(()) => out.created.push(w.clone()),
                    Err(e) => out.errors.push(e),
                }
            }
        }
        for e in &existing {
            if !wanted
                .iter()
                .any(|w| w.kind == e.kind && w.content == e.content)
            {
                match self.delete(&zone, &e.id).await {
                    Ok(()) => out.deleted.push(Record::new(&e.name, &e.kind, &e.content)),
                    Err(err) => out.errors.push(err),
                }
            }
        }
        out
    }

    pub async fn sync(&self, plan: &[Record]) -> Sync {
        let mut by_name: BTreeMap<&str, Vec<Record>> = BTreeMap::new();
        for r in plan.iter().filter(|r| r.kind == "A" || r.kind == "AAAA") {
            by_name.entry(r.name.as_str()).or_default().push(r.clone());
        }
        let mut out = Sync::default();
        for (name, wanted) in by_name {
            let s = self.sync_name(name, &["A", "AAAA"], &wanted).await;
            out.created.extend(s.created);
            out.deleted.extend(s.deleted);
            out.errors.extend(s.errors);
        }
        out
    }

    pub async fn add_txt(&self, name: &str, value: &str) -> Result<(), String> {
        let (zone, _) = self.zone_id(name).await?;
        let existing = self.records(&zone, name).await?;
        if existing
            .iter()
            .any(|r| r.kind == "TXT" && r.content.trim_matches('"') == value)
        {
            return Ok(());
        }
        self.create(&zone, &Record::new(name, "TXT", value)).await
    }

    pub async fn remove_txt(&self, name: &str, value: &str) -> Result<(), String> {
        let (zone, _) = self.zone_id(name).await?;
        for r in self.records(&zone, name).await? {
            if r.kind == "TXT" && r.content.trim_matches('"') == value {
                self.delete(&zone, &r.id).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::tests::comb;
    use crate::names::placement_of;

    #[test]
    fn plans_point_public_domains_at_entry_servers_of_their_cells() {
        let (f, _, _) = comb();
        let state = f.state();
        let p = plan(&state, &placement_of(&state));
        assert!(p.missing.is_empty(), "{:?}", p.missing);
        assert!(!p.records.is_empty());
        assert!(p.records.iter().all(|r| r.name == "shop.example.org"));
        let mad_entries = entry_ips(&state, &BTreeSet::from([CellId::new("madrid").unwrap()]));
        assert_eq!(
            p.records
                .iter()
                .map(|r| r.content.clone())
                .collect::<BTreeSet<_>>(),
            mad_entries
                .iter()
                .map(IpAddr::to_string)
                .collect::<BTreeSet<_>>()
        );
    }

    #[test]
    fn entry_servers_that_stop_reporting_leave_the_records_but_never_all_of_them() {
        let (f, _, _) = comb();
        let state = f.state();
        let placement = placement_of(&state);
        let madrid = CellId::new("madrid").unwrap();
        let entries = crate::names::entry_servers(&state, &madrid);
        assert!(entries.len() >= 2, "{entries:?}");
        let now = 1_000_000;
        let mut reports = BTreeMap::new();
        for (i, s) in entries.iter().enumerate() {
            let at = if i == 0 {
                now - STALE_MS - 1
            } else {
                now - 1_000
            };
            reports.insert(
                s.id.clone(),
                ServerReport::empty(s.id.clone(), madrid.clone(), at),
            );
        }
        let down = down_entries(&state, &reports, &[], now);
        assert_eq!(down, BTreeSet::from([entries[0].id.clone()]));
        let live = live_plan(&state, &placement, &down);
        assert_eq!(live.left_out, vec![entries[0].id.clone()]);
        assert!(!live.records.iter().any(|r| r.content == entries[0].address));
        assert_eq!(
            live.records.len(),
            plan(&state, &placement).records.len() - 1
        );
        let all: BTreeSet<ServerId> = entries.iter().map(|s| s.id.clone()).collect();
        let none_left = live_plan(&state, &placement, &all);
        assert!(none_left.left_out.is_empty());
        assert_eq!(none_left.records, plan(&state, &placement).records);
        let silent = down_entries(&state, &BTreeMap::new(), &[(madrid.clone(), Some(5))], now);
        assert_eq!(silent, all);
        assert!(down_entries(&state, &BTreeMap::new(), &[], now).is_empty());
    }

    #[test]
    fn zones_hold_soa_ns_and_records() {
        let records = vec![
            Record::new("shop.example.org", "A", "10.0.0.1"),
            Record::new("_acme-challenge.shop.example.org", "TXT", "abc\"d"),
            Record::new("api.shop.example.co.uk", "AAAA", "fd00::1"),
        ];
        let zs = zones(
            &records,
            &["10.0.0.1".parse().unwrap(), "fd00::2".parse().unwrap()],
            &["example.co.uk".into()],
            7,
        );
        assert_eq!(zs.len(), 2);
        assert_eq!(zs[0].name, "example.co.uk");
        let org = &zs[1];
        assert_eq!(org.name, "example.org");
        assert!(
            org.text
                .contains("example.org. 60 IN SOA ns1.example.org. hostmaster.example.org. 7 ")
        );
        assert!(org.text.contains("ns2.example.org. 60 IN AAAA fd00::2"));
        assert!(org.text.contains("shop.example.org. 60 IN A 10.0.0.1"));
        assert!(org.text.contains("IN TXT \"abc_d\""));
        let toml = hickory_toml(&zs, 53, "/etc/celliary-dns");
        assert!(
            toml.contains("zone = \"example.org\"") && toml.contains("file = \"example.org.zone\"")
        );
        assert_eq!(zone_of("*.a.example.org", &[]), "example.org");
        assert_eq!(zone_of("example.org", &[]), "example.org");
    }
}
