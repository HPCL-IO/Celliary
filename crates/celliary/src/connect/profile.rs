use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

/// Only connection metadata is imported. Never copy a credential into the profile.
#[derive(Deserialize, Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub identity: PathBuf,
    #[serde(default)]
    pub cell: Option<String>,
    #[serde(default)]
    pub hosts: Vec<Voter>,
}

#[derive(Deserialize, Serialize, Debug, PartialEq)]
pub struct Voter {
    pub server: String,
    pub address: String,
    #[serde(alias = "host_key")]
    pub pin: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    roles: Vec<String>,
}

#[derive(Deserialize)]
struct Inventory {
    host: Vec<Voter>,
}

#[derive(Deserialize)]
struct Plan {
    server: Vec<Member>,
}

#[derive(Deserialize)]
struct Member {
    id: String,
    cell: String,
    roles: Vec<String>,
}

pub fn saved() -> PathBuf {
    celliary::config_dir().join("connect.json")
}

pub fn default_profile() -> Option<PathBuf> {
    [
        saved(),
        celliary::config_dir().join("first/setup-profile.json"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|_| format!("Cannot open {}.", path.display()))
}

fn has_vote(roles: &[String]) -> bool {
    roles.iter().any(|r| r == "voter")
}

impl Profile {
    pub fn load(file: &Path) -> Result<Self, String> {
        let profile = Self::metadata(file)?;
        if !profile.identity.is_absolute() {
            return Err("The profile needs an absolute path to the operator SSH key.".into());
        }
        Ok(profile)
    }

    /// Validate the destination before the desktop asks for a local SSH identity.
    pub fn metadata(file: &Path) -> Result<Self, String> {
        let mut profile:Self=serde_json::from_str(&read(file)?).map_err(|_|"Choose a Celliary setup.json, setup-profile.json or connect.json with an operator SSH key path.")?;
        if file.file_name().is_some_and(|s| s == "setup.json") && profile.hosts.is_empty() {
            let base = file.parent().ok_or("Missing kit directory.")?;
            let inventory: Inventory = toml::from_str(&read(&base.join("inventory.toml"))?)
                .map_err(|_| "Invalid kit inventory.")?;
            profile.hosts = inventory.host;
            let plan = base.join("plan.toml");
            if plan.exists() {
                let plan: Plan = toml::from_str(&read(&plan)?).map_err(|_| "Invalid kit plan.")?;
                profile.hosts.retain(|h| {
                    plan.server.iter().any(|m| {
                        m.id == h.server
                            && has_vote(&m.roles)
                            && profile.cell.as_ref().is_none_or(|c| c == &m.cell)
                    })
                });
            }
        }
        profile
            .hosts
            .retain(|h| h.roles.is_empty() || has_vote(&h.roles));
        if profile.hosts.is_empty() {
            return Err("The profile has no panel voters.".into());
        }
        let mut ids = BTreeSet::new();
        let mut pins = BTreeSet::new();
        for h in &profile.hosts {
            let (host, port) = h.address.split_once(':').unwrap_or((&h.address, "22"));
            let pin = h.pin.strip_prefix("SHA256:").unwrap_or_default();
            if host.is_empty()
                || host.len() > 253
                || !host
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
                || port.parse::<u16>().unwrap_or_default() == 0
                || h.server.is_empty()
                || !h
                    .server
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                || pin.len() != 43
                || !pin
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/'))
                || !ids.insert(&h.server)
                || !pins.insert(&h.pin)
            {
                return Err(
                    "Check the voter IDs, SSH addresses and distinct SHA256 host fingerprints."
                        .into(),
                );
            }
        }
        Ok(profile)
    }

    pub fn remember(&self) -> Result<(), String> {
        self.save_to(&saved())
            .map_err(|e| format!("Cannot save the connection profile. {e}"))
    }

    fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(&serde_json::to_vec_pretty(self)?)?;
        temp.as_file().sync_all()?;
        temp.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kit_import_selects_only_voters_and_remembers_no_secrets() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path();
        let f = base.join("setup.json");
        let saved = base.join("connect.json");
        let key = base.join("operator");
        fs::write(
            &f,
            json!({"identity":key,"cell":"west","owner":"synthetic","password":"synthetic"})
                .to_string(),
        )
        .unwrap();
        let mut inventory = String::new();
        let mut plan = String::new();
        for (id, cell, role) in [
            ("a", "west", "worker"),
            ("b", "west", "voter"),
            ("c", "east", "voter"),
        ] {
            inventory += &format!(
                "[[host]]\nserver='{id}'\naddress='{id}.example'\nhost_key='SHA256:{}'\npassword_file='synthetic'\n",
                id.repeat(43)
            );
            plan += &format!("[[server]]\nid='{id}'\ncell='{cell}'\nroles=['{role}']\n");
        }
        fs::write(base.join("inventory.toml"), inventory).unwrap();
        fs::write(base.join("plan.toml"), plan).unwrap();
        let p = Profile::load(&f).unwrap();
        assert_eq!(p.hosts.len(), 1);
        assert_eq!(p.hosts[0].server, "b");
        p.save_to(&saved).unwrap();
        assert_eq!(p, Profile::load(&saved).unwrap());
        assert!(!read(&saved).unwrap().contains("synthetic"));
    }

    #[test]
    fn invalid_or_ambiguous_profiles_are_rejected() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("setup-profile.json");
        let mut host = json!({"server":"a","address":"192.0.2.1","pin":"SHA256:short"});
        let identity = d.path().join("key");
        let valid = |h: &serde_json::Value, key: &Path| {
            fs::write(&f, json!({"hosts":h,"identity":key}).to_string()).unwrap();
            Profile::load(&f).is_ok()
        };
        assert!(!valid(&json!([host]), &identity));
        host["pin"] = format!("SHA256:{}", "a".repeat(43)).into();
        assert!(valid(&json!([host]), &identity));
        assert!(!valid(&json!([host]), Path::new("relative.key")));
        assert!(!valid(&json!([host, host]), &identity));
        host["roles"] = json!(["worker"]);
        assert!(!valid(&json!([host]), &identity));
    }
}
