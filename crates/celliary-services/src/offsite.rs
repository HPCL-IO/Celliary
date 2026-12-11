use crate::config::ExtraRepo;
use crate::s3::Client;
use celliary_core::crypto::KeyPair;
use celliary_core::{CellId, CombState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ESCROW_PREFIX: &str = "celliary-escrow";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealedTo {
    pub key: String,
    pub sealed: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Escrow {
    pub comb: String,
    pub cell: CellId,
    pub at_ms: u64,
    pub to: Vec<SealedTo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contents {
    pub cell: CellId,
    pub at_ms: u64,
    pub secrets: BTreeMap<String, BTreeMap<String, String>>,
}

pub fn context(comb: &str, cell: &CellId) -> String {
    format!("celliary-offsite-escrow-v1\n{comb}\n{cell}")
}

pub fn object_key(cell: &CellId) -> String {
    format!("{ESCROW_PREFIX}/{cell}.json")
}

pub fn recipients(state: &CombState) -> Vec<String> {
    let Some(c) = &state.comb else {
        return Vec::new();
    };
    let mut keys = vec![c.root_public.clone()];
    if let Some(t) = &c.root_threshold {
        keys.extend(t.keys.iter().cloned());
    }
    keys.retain(|k| !k.trim().is_empty());
    keys.sort();
    keys.dedup();
    keys
}

pub fn seal(
    state: &CombState,
    cell: &CellId,
    at_ms: u64,
    secrets: BTreeMap<String, BTreeMap<String, String>>,
) -> Result<Escrow, String> {
    let comb = state
        .comb
        .as_ref()
        .map(|c| c.id.to_string())
        .ok_or("the comb is not in the journal yet")?;
    let keys = recipients(state);
    if keys.is_empty() {
        return Err("the comb has no root key to seal the escrow to".into());
    }
    let contents = Contents {
        cell: cell.clone(),
        at_ms,
        secrets,
    };
    let ctx = context(&comb, cell);
    let to = keys
        .into_iter()
        .map(|key| {
            celliary_secrets::seal::seal_json(&key, &ctx, &contents)
                .map(|sealed| SealedTo { key, sealed })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Escrow {
        comb,
        cell: cell.clone(),
        at_ms,
        to,
    })
}

pub fn open(escrow: &Escrow, key: &KeyPair) -> Result<Contents, String> {
    let mine = key.public_b64();
    let s = escrow
        .to
        .iter()
        .find(|s| s.key == mine)
        .ok_or("this key is not one the escrow was sealed to")?;
    let contents: Contents =
        celliary_secrets::seal::open_json(key, &context(&escrow.comb, &escrow.cell), &s.sealed)?;
    if contents.cell != escrow.cell {
        return Err("the escrow names another cell than its contents".into());
    }
    Ok(contents)
}

pub fn endpoint_url(endpoint: &str) -> String {
    if endpoint.contains("://") {
        endpoint.to_string()
    } else {
        format!("https://{endpoint}")
    }
}

pub async fn upload(
    repo: &ExtraRepo,
    access_key: &str,
    secret_key: &str,
    escrow: &Escrow,
) -> Result<(), String> {
    let client = Client::new(
        &endpoint_url(&repo.endpoint),
        &repo.region,
        access_key,
        secret_key,
        None,
        repo.verify_tls,
    )?;
    let body = serde_json::to_vec_pretty(escrow).map_err(|e| e.to_string())?;
    client
        .put_object(&repo.bucket, &object_key(&escrow.cell), body)
        .await
        .map_err(|e| format!("extra repository {}: escrow: {e}", repo.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use celliary_core::fixture::Fixture;

    #[test]
    fn the_escrow_opens_only_with_the_root_key_and_names_its_cell() {
        let mut f = Fixture::new("acme");
        f.standard_cell("madrid", "eu", "Madrid", 40.4, -3.7);
        let state = f.state();
        let cell = CellId::new("madrid").unwrap();
        let secrets = BTreeMap::from([(
            "services/madrid/backup".to_string(),
            BTreeMap::from([("key".to_string(), "generated-test-cipher".to_string())]),
        )]);
        let escrow = seal(&state, &cell, 42, secrets.clone()).unwrap();
        assert_eq!(escrow.to.len(), 1);
        let text = serde_json::to_string(&escrow).unwrap();
        assert!(!text.contains("generated-test-cipher"));
        let opened = open(&escrow, &f.root).unwrap();
        assert_eq!(opened.secrets, secrets);
        assert_eq!(opened.at_ms, 42);
        assert!(open(&escrow, &KeyPair::generate()).is_err());
        let mut moved = escrow.clone();
        moved.cell = CellId::new("frankfurt").unwrap();
        assert!(open(&moved, &f.root).is_err());
        assert_eq!(object_key(&cell), "celliary-escrow/madrid.json");
        assert_eq!(endpoint_url("s3.example.net"), "https://s3.example.net");
        assert_eq!(
            endpoint_url("http://127.0.0.1:9000"),
            "http://127.0.0.1:9000"
        );
    }
}
