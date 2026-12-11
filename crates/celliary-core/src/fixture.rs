use crate::action::{Action, Draft};
use crate::crypto::KeyPair;
use crate::entry::{Author, Entry, VersionVector};
use crate::hlc::Hlc;
use crate::id::*;
use crate::model::*;
use crate::state::CombState;
use crate::writer::EntryWriter;
use std::collections::{BTreeMap, BTreeSet};

pub struct Fixture {
    pub comb: CombId,
    pub root: KeyPair,
    pub genesis: EntryWriter,
    pub entries: Vec<Entry>,
    pub writers: BTreeMap<ServerId, EntryWriter>,
    pub keys: BTreeMap<ServerId, KeyPair>,
    pub clock_ms: u64,
}

pub struct SiteSpec<'a> {
    pub id: &'a str,
    pub city: &'a str,
    pub lat: f64,
    pub lon: f64,
}

impl Fixture {
    pub fn new(comb: &str) -> Self {
        let root = KeyPair::generate();
        Self::with_root(comb, root)
    }

    pub fn with_root(comb: &str, root: KeyPair) -> Self {
        let comb = CombId::new(comb).expect("valid comb id");
        let mut f = Self {
            comb: comb.clone(),
            genesis: EntryWriter::genesis(root.clone()),
            root: root.clone(),
            entries: Vec::new(),
            writers: BTreeMap::new(),
            keys: BTreeMap::new(),
            clock_ms: 1_765_000_000_000,
        };
        f.root_write(Action::CombInit {
            comb,
            name: "Test comb".into(),
            root_public: root.public_b64(),
        });
        f.root_write(Action::AdminGrant {
            admin: AdminId::new("owner").unwrap(),
            name: "Owner".into(),
            role: AdminRole::Admin,
            scope: Scope::Comb,
            public_key: None,
            adapters: BTreeSet::from([AdapterKind::KeyFile]),
        });
        f
    }

    pub fn tick(&mut self) -> Hlc {
        self.clock_ms += 10;
        Hlc::new(self.clock_ms, 0)
    }

    pub fn vv(&self) -> VersionVector {
        let mut vv = VersionVector::new();
        for e in &self.entries {
            let v = vv.entry(e.id.origin.clone()).or_insert(0);
            *v = (*v).max(e.id.seq);
        }
        vv
    }

    pub fn root_write(&mut self, action: Action) -> Entry {
        let hlc = self.tick();
        let seen = self.vv();
        let e = self
            .genesis
            .write(hlc, Author::Root, seen, Draft::new(action));
        self.entries.push(e.clone());
        e
    }

    pub fn add_cell(
        &mut self,
        cell: &str,
        zone: &str,
        city: &str,
        lat: f64,
        lon: f64,
        sites: &[SiteSpec],
    ) -> CellId {
        let id = CellId::new(cell).unwrap();
        self.root_write(Action::CellCreate {
            cell: id.clone(),
            name: city.to_string(),
            zone: ZoneId::new(zone).unwrap(),
            city: city.to_string(),
            geo: GeoPoint::new(lat, lon),
            guardians: vec![],
            s3: S3Choice::Bundled,
        });
        for s in sites {
            self.root_write(Action::SiteCreate {
                cell: id.clone(),
                site: SiteId::new(s.id).unwrap(),
                name: s.id.to_string(),
                city: s.city.to_string(),
                geo: GeoPoint::new(s.lat, s.lon),
            });
        }
        id
    }

    pub fn add_server(&mut self, server: &str, cell: &str, site: &str, roles: &[Role]) -> ServerId {
        let id = ServerId::new(server).unwrap();
        let key = KeyPair::generate();
        self.root_write(Action::ServerJoin {
            server: id.clone(),
            cell: CellId::new(cell).unwrap(),
            site: SiteId::new(site).unwrap(),
            address: format!("10.0.0.{}", self.keys.len() + 10),
            roles: roles.iter().copied().collect(),
            public_key: key.public_b64(),
            os: "debian-13".into(),
            cpu: 8,
            memory_mb: 32_768,
            disk_gb: 500,
        });
        self.writers.insert(
            id.clone(),
            EntryWriter::node(id.clone(), CellId::new(cell).unwrap(), key.clone(), 1),
        );
        self.keys.insert(id.clone(), key);
        id
    }

    pub fn standard_cell(
        &mut self,
        cell: &str,
        zone: &str,
        city: &str,
        lat: f64,
        lon: f64,
    ) -> Vec<ServerId> {
        let sites: Vec<(String, f64, f64)> = (0..3)
            .map(|i| {
                (
                    format!("{cell}-{}", ["a", "b", "c"][i]),
                    lat + i as f64 * 0.05,
                    lon + i as f64 * 0.05,
                )
            })
            .collect();
        let specs: Vec<SiteSpec> = sites
            .iter()
            .map(|(id, la, lo)| SiteSpec {
                id,
                city,
                lat: *la,
                lon: *lo,
            })
            .collect();
        self.add_cell(cell, zone, city, lat, lon, &specs);
        let mut out = Vec::new();
        for (site, _, _) in &sites {
            out.push(self.add_server(
                &format!("{site}-1"),
                cell,
                site,
                &[Role::Voter, Role::Entry, Role::Worker],
            ));
            out.push(self.add_server(&format!("{site}-2"), cell, site, &[Role::Worker]));
        }
        out
    }

    pub fn write(&mut self, server: &ServerId, author: Author, action: Action) -> Entry {
        let seen = self.vv();
        self.write_seen(server, author, Draft::new(action), seen)
    }

    pub fn write_seen(
        &mut self,
        server: &ServerId,
        author: Author,
        draft: Draft,
        seen: VersionVector,
    ) -> Entry {
        let hlc = self.tick();
        let w = self.writers.get_mut(server).expect("server has a writer");
        let e = w.write(hlc, author, seen, draft);
        self.entries.push(e.clone());
        e
    }

    pub fn state(&self) -> CombState {
        CombState::replay(&self.entries)
    }
}
