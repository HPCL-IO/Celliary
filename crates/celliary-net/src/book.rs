use celliary_core::{AppId, CombState, LevelId};
use std::collections::{BTreeMap, BTreeSet};

pub const BOOK_PORTS: (u16, u16) = (30_000, 39_999);

pub fn book_key(level: &LevelId, app: &AppId, component: &str, port: &str) -> String {
    format!("{level}/{app}/{component}/{port}")
}

fn fnv(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub fn book_keys(state: &CombState) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for apps in state.apps.values() {
        for info in apps.values() {
            for text in std::iter::once(&info.manifest).chain(info.previous_manifest.iter()) {
                let Ok(m) = celliary_manifest::parse(text) else {
                    continue;
                };
                for (component, c) in &m.components {
                    for name in c.ports.keys() {
                        keys.insert(book_key(&info.level, &info.app, component, name));
                    }
                }
            }
        }
    }
    keys
}

pub fn port_book(state: &CombState) -> BTreeMap<String, u16> {
    assign(book_keys(state))
}

pub fn assign(keys: BTreeSet<String>) -> BTreeMap<String, u16> {
    let size = (BOOK_PORTS.1 - BOOK_PORTS.0) as u64 + 1;
    let mut taken = BTreeSet::new();
    let mut out = BTreeMap::new();
    for key in keys.into_iter().take(size as usize) {
        let mut slot = fnv(&key) % size;
        while taken.contains(&slot) {
            slot = (slot + 1) % size;
        }
        taken.insert(slot);
        out.insert(key, BOOK_PORTS.0 + slot as u16);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_server_gets_the_same_ports_and_a_new_key_moves_none_without_a_clash() {
        let keys: BTreeSet<String> = (0..200).map(|i| format!("prod/app{i}/web/http")).collect();
        let a = assign(keys.clone());
        let b = assign(keys.clone());
        assert_eq!(a, b);
        assert_eq!(a.len(), 200);
        let ports: BTreeSet<u16> = a.values().copied().collect();
        assert_eq!(ports.len(), 200);
        assert!(
            ports
                .iter()
                .all(|p| (BOOK_PORTS.0..=BOOK_PORTS.1).contains(p))
        );
        let mut more = keys;
        more.insert("stage/new/api/grpc".into());
        let c = assign(more);
        let moved = a.iter().filter(|(k, p)| c.get(*k) != Some(*p)).count();
        assert!(moved <= 1);
    }

    #[test]
    fn keys_come_from_current_and_previous_manifests() {
        use celliary_core::fixture::Fixture;
        let mut f = Fixture::new("acme");
        let mad = f.standard_cell("mad", "es", "Madrid", 40.4, -3.7);
        let owner = celliary_core::Author::Admin(celliary_core::AdminId::new("owner").unwrap());
        f.write(
            &mad[0],
            owner.clone(),
            celliary_core::Action::LevelCreate {
                level: "prod".parse().unwrap(),
                name: "Production".into(),
                kind: celliary_core::LevelKind::Production,
                priority: 10,
                servers: None,
                domain_prefix: None,
                resource_share: 100,
            },
        );
        let manifest = |port: &str| {
            format!(
                "[app]\nname = \"shop\"\ncells = [\"mad\"]\n\n[component.web]\nimage = \"r/web@sha256:1\"\nports = {{ {port} = 8080 }}\n"
            )
        };
        for (v, port) in [("1", "http"), ("2", "web")] {
            f.write(
                &mad[0],
                owner.clone(),
                celliary_core::Action::AppDeploy {
                    level: "prod".parse().unwrap(),
                    app: "shop".parse().unwrap(),
                    manifest: manifest(port),
                    version: v.into(),
                },
            );
        }
        let keys = book_keys(&f.state());
        assert_eq!(
            keys,
            BTreeSet::from([
                "prod/shop/web/http".to_string(),
                "prod/shop/web/web".to_string()
            ])
        );
    }
}
