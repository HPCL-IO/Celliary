use celliary_core::*;
use std::collections::{BTreeMap, BTreeSet};

pub const DUTY: &str = "services";
pub const PREFIX: &str = "celliary-services";

pub fn fnv(text: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

pub fn short_hash(text: &str) -> String {
    format!("{:08x}", fnv(text) as u32)
}

pub fn allocate_slots(keys: &BTreeSet<String>, slots: u16) -> BTreeMap<String, u16> {
    let slots = slots.max(1);
    let mut ordered: Vec<&String> = keys.iter().collect();
    ordered.sort_by_key(|k| (fnv(k) % slots as u64, (*k).clone()));
    let mut used: BTreeSet<u16> = BTreeSet::new();
    let mut out = BTreeMap::new();
    for k in ordered {
        if used.len() >= slots as usize {
            break;
        }
        let mut s = (fnv(k) % slots as u64) as u16;
        while used.contains(&s) {
            s = (s + 1) % slots;
        }
        used.insert(s);
        out.insert(k.clone(), s);
    }
    out
}

pub fn scope(cell: &CellId, level: &LevelId) -> String {
    format!("{cell}-{level}")
}

fn bounded(text: String, max: usize, sep: char) -> String {
    if text.len() <= max {
        return text;
    }
    let h = short_hash(&text);
    let keep = max - h.len() - 1;
    let mut cut: String = text.chars().take(keep).collect();
    while cut.ends_with(sep) {
        cut.pop();
    }
    format!("{cut}{sep}{h}")
}

pub fn pg_ident(app: &AppId, name: &str) -> String {
    bounded(
        format!("{app}_{name}").replace('-', "_").to_lowercase(),
        63,
        '_',
    )
}

pub fn bucket_name(cell: &CellId, level: &LevelId, app: &AppId, bucket: &str) -> String {
    bounded(
        format!("{cell}-{level}-{app}-{bucket}")
            .replace('_', "-")
            .to_lowercase(),
        63,
        '-',
    )
}

pub fn backup_bucket(source: &CellId) -> String {
    bounded(format!("celliary-backup-{source}"), 63, '-')
}

pub fn stream_name(cell: &CellId, app: &AppId) -> String {
    format!("{cell}-{app}")
}

pub fn env_key(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

pub fn container(parts: &[&str]) -> String {
    let mut out = PREFIX.to_string();
    for p in parts {
        out.push('-');
        out.push_str(p);
    }
    out
}

pub fn podman_secret(parts: &[&str]) -> String {
    bounded(container(parts), 200, '-')
}

pub mod path {
    use celliary_core::*;

    pub fn root(cell: &CellId) -> String {
        format!("services/{cell}/")
    }

    pub fn backup_key(cell: &CellId) -> String {
        format!("services/{cell}/backup")
    }

    pub fn pg(cell: &CellId, level: &LevelId) -> String {
        format!("services/{cell}/pg/{level}")
    }

    pub fn db(cell: &CellId, level: &LevelId, app: &AppId, name: &str) -> String {
        format!("services/{cell}/db/{level}/{app}/{name}")
    }

    pub fn s3_admin(cell: &CellId) -> String {
        format!("services/{cell}/s3/admin")
    }

    pub fn s3_app(cell: &CellId, level: &LevelId, app: &AppId) -> String {
        format!("services/{cell}/s3/app/{level}/{app}")
    }

    pub fn s3_guard(cell: &CellId, source: &CellId) -> String {
        format!("services/{cell}/s3/guard/{source}")
    }

    pub fn s3_tls(cell: &CellId) -> String {
        format!("services/{cell}/s3/tls")
    }

    pub fn repo(cell: &CellId, repo: &str) -> String {
        format!("services/{cell}/repo/{repo}")
    }

    pub fn iggy(cell: &CellId, level: &LevelId) -> String {
        format!("services/{cell}/iggy/{level}")
    }

    pub fn queue(cell: &CellId, level: &LevelId, app: &AppId) -> String {
        format!("services/{cell}/queue/{level}/{app}")
    }
}

pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).expect("the system has a random source");
    const ALPHABET: &[u8] = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    buf.iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect()
}

pub fn access_key() -> String {
    let mut buf = [0u8; 20];
    getrandom::fill(&mut buf).expect("the system has a random source");
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let body: String = buf
        .iter()
        .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
        .collect();
    format!("CEL{}", &body[..17])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    #[test]
    fn slots_are_unique_stable_and_in_range_for_random_key_sets() {
        let mut seed = 7;
        for _ in 0..200 {
            let n = (rng(&mut seed) % 40) as usize;
            let keys: BTreeSet<String> = (0..n)
                .map(|_| format!("cell{}-level{}", rng(&mut seed) % 9, rng(&mut seed) % 9))
                .collect();
            let slots = 1 + (rng(&mut seed) % 60) as u16;
            let a = allocate_slots(&keys, slots);
            assert_eq!(a.len(), keys.len().min(slots as usize));
            let used: BTreeSet<u16> = a.values().copied().collect();
            assert_eq!(used.len(), a.len());
            assert!(used.iter().all(|s| *s < slots));
            assert_eq!(a, allocate_slots(&keys, slots));
        }
    }

    #[test]
    fn adding_a_key_without_a_collision_keeps_the_others() {
        let keys: BTreeSet<String> = ["madrid-prod", "madrid-stage", "lisbon-prod"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let before = allocate_slots(&keys, 500);
        let mut more = keys.clone();
        more.insert("frankfurt-prod".into());
        let after = allocate_slots(&more, 500);
        for (k, s) in &before {
            if after.values().filter(|v| *v == s).count() == 1 {
                assert_eq!(after[k], *s);
            }
        }
    }

    #[test]
    fn names_fit_their_limits() {
        let cell = CellId::new("a".repeat(63)).unwrap();
        let level = LevelId::new("b".repeat(63)).unwrap();
        let app = AppId::new("c".repeat(63)).unwrap();
        let b = bucket_name(&cell, &level, &app, "files");
        assert!(b.len() <= 63 && !b.ends_with('-'));
        assert_eq!(b, bucket_name(&cell, &level, &app, "files"));
        assert_ne!(b, bucket_name(&cell, &level, &app, "other"));
        let id = pg_ident(&app, "main");
        assert!(id.len() <= 63);
        assert!(backup_bucket(&cell).len() <= 63);
        assert_eq!(
            pg_ident(&AppId::new("my-shop").unwrap(), "main-db"),
            "my_shop_main_db"
        );
        assert_eq!(env_key("main-db"), "MAIN_DB");
    }

    #[test]
    fn generated_tokens_have_the_requested_shape() {
        let t = random_token(32);
        assert_eq!(t.len(), 32);
        assert_ne!(t, random_token(32));
        let k = access_key();
        assert_eq!(k.len(), 20);
        assert!(k.starts_with("CEL"));
    }
}
