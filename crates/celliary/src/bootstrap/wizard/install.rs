use super::super::{self as boot, Host, Inventory};
use super::{Result, Shared, progress, tunnel};
use crate::{client, join};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Form {
    pub mode: String,
    pub hosts: Vec<Server>,
    pub identity: String,
    pub output: String,
    pub binary: String,
    pub panel: String,
    pub plan: String,
    pub policy: String,
    pub latency: f64,
    pub port: Option<u16>,
    pub mount: bool,
    pub resume: bool,
    pub root: String,
    pub owner: String,
    pub owner_file: String,
    pub admin: String,
    pub cell: String,
    pub first_cell: String,
    pub site: String,
    pub roles: Vec<String>,
    pub greptime: String,
    pub peers: Vec<String>,
    pub extension: Option<super::mesh::Extension>,
    pub action: String,
    pub disk: String,
    pub serial: String,
    pub firewall_peers: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Server {
    pub server: String,
    pub address: String,
    pub user: String,
    pub pin: String,
    pub method: String,
    pub key: String,
    pub password: String,
    pub private_ip: String,
    pub site: String,
    pub roles: Vec<String>,
}

pub(super) fn form(value: Value) -> Result<Form> {
    serde_json::from_value(value)
        .map_err(|_| "Review the form. Use valid numbers for ports and latency.".into())
}

pub(super) fn endpoint(address: &str) -> Result<()> {
    let (name, port) = address.split_once(':').unwrap_or((address, "22"));
    if name.is_empty()
        || name.len() > 253
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
        || port.parse::<u16>().unwrap_or(0) == 0
    {
        return Err("Enter an SSH host or IPv4 address with an optional port.".into());
    }
    Ok(())
}

pub(super) fn path(input: &str) -> Option<PathBuf> {
    (!input.trim().is_empty()).then(|| PathBuf::from(input.trim()))
}

impl Server {
    pub(super) fn host(mut self) -> Result<Host> {
        self.take_host()
    }
    fn take_host(&mut self) -> Result<Host> {
        endpoint(&self.address)?;
        if self.server.parse::<celliary_core::ServerId>().is_err() {
            return Err(
                "Server IDs start with a letter and use lowercase letters, digits and hyphens."
                    .into(),
            );
        }
        let Some(pin) = self.pin.strip_prefix("SHA256:") else {
            return Err("Verify the SSH fingerprint before connecting.".into());
        };
        if pin.len() != 43
            || !pin
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
        {
            return Err(format!(
                "{} needs a valid SHA256 host key fingerprint.",
                self.server
            ));
        }
        let mut h = Host {
            server: self.server.clone(),
            address: self.address.clone(),
            host_key: self.pin.clone(),
            user: Some(self.user.clone()),
            identity: None,
            password: None,
            password_file: None,
        };
        match self.method.as_str() {
            "operator" => {}
            "key" if path(&self.key).is_some() => h.identity = path(&self.key),
            "password" if !self.password.is_empty() => {
                h.password = Some(Zeroizing::new(std::mem::take(&mut self.password)))
            }
            "file" if path(&self.key).is_some() => h.password_file = path(&self.key),
            _ => return Err(format!("Complete the login method for {}.", h.server)),
        }
        Ok(h)
    }
}

pub(super) fn load(file: &str) -> Result<Value> {
    let bytes = std::fs::read_to_string(file).map_err(|_| "Cannot read this inventory.")?;
    let inv: Inventory = toml::from_str(&bytes)
        .map_err(|_| "Invalid inventory. Check the host entries and SSH fields.")?;
    let hosts:Vec<_>=inv.host.into_iter().enumerate().map(|(i,h)|{
        let method=if h.identity.is_some(){"key"}else if h.password_file.is_some(){"file"}else{"operator"};
        json!({"server":h.server,"user":h.user.as_deref().unwrap_or("root"),"address":h.address,
            "pin":h.host_key,"method":method,"key":h.identity.or(h.password_file),"privateIp":format!("10.74.19.{}",i+1)})
    }).collect();
    Ok(json!({"hosts":hosts}))
}

pub(super) fn defaults(kit: Option<&Path>) -> Value {
    let exe = std::env::current_exe().unwrap_or_default();
    let base = kit.or(exe.parent()).unwrap_or(Path::new("."));
    let existing = |name: &str| {
        let p = base.join(name);
        p.exists().then_some(p)
    };
    let out = if kit.is_some() {
        base.join("pilot")
    } else {
        client::config_dir().join("first")
    };
    if let Ok(saved) = profile(&out) {
        return saved;
    }
    let cfg: Value = kit
        .and_then(|dir| std::fs::read(dir.join("setup.json")).ok())
        .and_then(|buf| serde_json::from_slice(&buf).ok())
        .unwrap_or(Value::Null);
    let mut hosts = kit.and_then(|dir| load(&dir.join("inventory.toml").to_string_lossy()).ok());
    if out.join("initial").is_dir()
        && let Some(rows) = hosts.as_mut().and_then(|v| v["hosts"].as_array_mut())
    {
        for row in rows
            .iter_mut()
            .filter(|r| r["method"] == "operator" && r["user"] == "root")
        {
            row["user"] = "celliary-admin".into();
        }
    }
    let bin = existing("celliary-linux-amd64")
        .or_else(|| cfg!(target_os = "linux").then_some(exe.clone()));
    json!({"output":out,"plan":kit.and_then(|_|existing("plan.toml")),"binary":bin,
        "panel":existing("panel.tar.gz").or_else(||existing("dist")),"identity":cfg["identity"],
        "cell":cfg["cell"],"site":cfg["site"],"port":cfg["port"],"latency":cfg["latency"],"mount":cfg["mount"],"hosts":hosts.map(|h|h["hosts"].clone()),
        "ownerFile":out.join("initial/owner.json"),"resume":out.join("initial").is_dir(),"version":env!("CARGO_PKG_VERSION")})
}

fn public_profile(f: &Form) -> Value {
    let out = Path::new(&f.output);
    let hosts:Vec<_>=f.hosts.iter().map(|h|json!({
        "server":h.server,"address":h.address,"user":crate::access::ADMIN,
        "pin":h.pin,"method":"operator","privateIp":h.private_ip,"roles":h.roles,"site":h.site
    })).collect();
    json!({"output":out,"hosts":hosts,"identity":path(&f.identity).unwrap_or_else(||out.join("operator_ed25519")),
        "ownerFile":out.join("initial/owner.json"),"plan":f.plan,"binary":f.binary,"panel":f.panel,
        "port":f.port,"latency":f.latency,"policy":f.policy,"mount":f.mount,"firstCell":f.first_cell,
        "cell":f.first_cell,"site":f.hosts.first().map(|h|&h.site),"resume":true,"version":env!("CARGO_PKG_VERSION")})
}

pub(super) fn profile(out: &Path) -> Result<Value> {
    if !out.join("initial/plan.sha256").is_file() {
        return Err(
            "Select the output directory containing initial and setup-profile.json.".into(),
        );
    }
    let raw = std::fs::read(out.join("setup-profile.json"))
        .map_err(|_| "Cannot find setup-profile.json.")?;
    let mut value: Value = serde_json::from_slice(&raw).map_err(|_| "Invalid setup profile.")?;
    if value["hosts"].as_array().is_none_or(|h| h.is_empty()) {
        return Err("No servers in this profile.".into());
    }
    value["output"] = json!(out);
    value["ownerFile"] = json!(out.join("initial/owner.json"));
    value["version"] = env!("CARGO_PKG_VERSION").into();
    value["resume"] = true.into();
    Ok(value)
}

fn automatic_plan(rows: &[Server], hosts: &[Host], cell: &str) -> Result<crate::genesis::CombPlan> {
    if hosts.len() < 3 || hosts.len() != rows.len() {
        return Err("Provide at least three hosts.".into());
    }
    let mut plan = boot::automatic(&hosts[..3]);
    let group = &mut plan.cells[0];
    group.id = cell.into();
    group.name = cell.into();
    for (site, row) in group.sites.iter_mut().zip(rows) {
        site.id = row.site.clone();
    }
    let template = plan.servers[0].clone();
    plan.servers = rows
        .iter()
        .map(|row| crate::genesis::ServerPlan {
            id: row.server.clone(),
            site: row.site.clone(),
            cell: cell.into(),
            address: row.private_ip.clone(),
            roles: row.roles.clone(),
            ..template.clone()
        })
        .collect();
    Ok(plan)
}

// Bind operator approval to the contents as well as the paths in the form.
pub(super) fn sources(input: &Value) -> Result<String> {
    use sha2::{Digest, Sha256};
    fn hash_file(sum: &mut Sha256, file: &Path) -> Result<()> {
        let mut reader =
            std::fs::File::open(file).map_err(|_| format!("Cannot open {}", file.display()))?;
        if !reader.metadata().is_ok_and(|m| m.is_file()) {
            return Err("Choose regular input files.".into());
        }
        let mut part = Sha256::new();
        use std::io::Read;
        let mut buf = [0u8; 32768];
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|_| "Cannot read an installation file.")?;
            if n == 0 {
                break;
            }
            part.update(&buf[..n]);
        }
        sum.update(Sha256::digest(file.as_os_str().as_encoded_bytes()));
        sum.update(part.finalize());
        Ok(())
    }

    fn tree(sum: &mut Sha256, dir: &Path) -> Result<()> {
        let mut entries = std::fs::read_dir(dir)
            .and_then(|dir| dir.collect::<std::io::Result<Vec<_>>>())
            .map_err(|_| "Cannot read the panel directory.")?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                tree(sum, &entry.path())?;
            } else if kind.is_file() {
                hash_file(sum, &entry.path())?;
            } else {
                return Err("Use regular files in the panel directory.".into());
            }
        }
        Ok(())
    }

    let mut sum = Sha256::new();
    let join = input["mode"] == "join";
    for k in [
        "identity",
        "binary",
        "panel",
        if join { "ownerFile" } else { "plan" },
    ] {
        if let Some(file) = input[k].as_str().and_then(path) {
            if k == "panel" && file.is_dir() {
                tree(&mut sum, &file)?;
            } else {
                hash_file(&mut sum, &file)?;
            }
        }
    }
    for row in input["hosts"].as_array().into_iter().flatten() {
        if let Some(file) = row["key"].as_str().and_then(path) {
            hash_file(&mut sum, &file)?;
        }
    }
    if !join && let Some(out) = input["output"].as_str().and_then(path) {
        let generated = out.join("operator_ed25519");
        if generated.is_file() && input["identity"] == "" {
            hash_file(&mut sum, &generated)?;
        }
        if input["resume"] == true {
            tree(&mut sum, &out.join("initial"))?;
        }
    }
    Ok(hex::encode(sum.finalize()))
}

fn validate_tree(dir: &Path) -> Result<()> {
    for file in std::fs::read_dir(dir).map_err(|_| "Cannot read the panel directory.")? {
        let file = file.map_err(|e| e.to_string())?;
        let ty = file.file_type().map_err(|e| e.to_string())?;
        if ty.is_dir() {
            validate_tree(&file.path())?;
        } else if !ty.is_file()
            || !matches!(
                file.path().extension().and_then(|v| v.to_str()),
                Some(
                    "html"
                        | "css"
                        | "js"
                        | "mjs"
                        | "wasm"
                        | "svg"
                        | "ico"
                        | "png"
                        | "txt"
                        | "json"
                        | "geojson"
                        | "gz"
                        | "woff2"
                )
            )
        {
            return Err("Use the built panel dist directory with only static assets.".into());
        }
    }
    Ok(())
}

fn panel(source: &str, temp: &Path) -> Result<Option<PathBuf>> {
    let Some(src) = path(source) else {
        return Ok(None);
    };
    let archive = if src.is_dir() {
        if !src.join("index.html").is_file() || !src.join("celliary_ui_bg.wasm").is_file() {
            return Err(
                "Choose a built panel directory containing index.html and celliary_ui_bg.wasm."
                    .into(),
            );
        }
        validate_tree(&src)?;
        progress("Packing the panel from its build directory");
        let dst = temp.join("panel.tar.gz");
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&dst)
            .arg("-C")
            .arg(&src)
            .arg(".")
            .status()
            .map_err(|_| "Install tar or select a panel archive.")?;
        if !status.success() {
            return Err("Could not package the panel.".into());
        }
        dst
    } else {
        src
    };
    let result = std::process::Command::new("tar")
        .arg("-tzf")
        .arg(&archive)
        .output()
        .map_err(|_| "Install tar to verify the panel archive.")?;
    let listing = String::from_utf8_lossy(&result.stdout);
    if !result.status.success()
        || !listing
            .lines()
            .any(|x| matches!(x, "index.html" | "./index.html"))
        || listing
            .lines()
            .any(|x| x.starts_with('/') || x.split('/').any(|p| p == ".."))
    {
        return Err(
            "Invalid panel archive. Use a trusted tar.gz with index.html at its root.".into(),
        );
    }
    Ok(Some(archive))
}

pub(super) async fn run(app: &Shared, mut f: Form, check: bool) -> Result<Value> {
    let policy = join::Policy {
        ssh_policy: match f.policy.as_str() {
            "keys-only" => join::SshPolicy::KeysOnly,
            "preserve" => join::SshPolicy::Preserve,
            _ => return Err("Select an SSH policy.".into()),
        },
        max_rtt_ms: f.latency,
    };
    if !f.latency.is_finite() || f.latency <= 0. || f.port == Some(0) {
        return Err("Use positive values for latency and the WireGuard port.".into());
    }
    let binary = path(&f.binary).ok_or("Select the Linux agent for your target servers.")?;
    if !boot::read(&binary)?.starts_with(b"\x7fELF") {
        return Err("Select a Linux ELF agent.".into());
    }
    let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let archive = panel(&f.panel, temp.path())?;
    let identity = path(&f.identity);
    progress(format!("{} · maximum mean RTT {} ms", f.policy, f.latency));
    if f.mode == "join" {
        if f.hosts.len() != 1 || f.roles.is_empty() {
            return Err("Select one server and at least one role.".into());
        }
        let row = f.hosts.pop().unwrap();
        let private_ip = row
            .private_ip
            .parse()
            .map_err(|_| "Enter the server's private IPv4 address.")?;
        let h = row.host()?;
        let admin_identity = identity.ok_or("Choose the current operator key.")?;
        let login = if h.password.is_none() && h.password_file.is_none() {
            Some(h.identity.unwrap_or_else(|| admin_identity.clone()))
        } else {
            None
        };
        let ui = archive.as_deref().map(boot::read).transpose()?;
        let api = tunnel::sign_in(app, &f).await?;
        let args = crate::JoinArgs {
            server: h.server,
            address: h.address,
            cell: f.cell,
            site: f.site,
            roles: f.roles.join(","),
            ssh_user: h.user.unwrap_or_default(),
            host_key: Some(h.host_key),
            admin_identity: Some(admin_identity),
            admin_ssh_key: None,
            identity: login,
            password_file: h.password_file,
            binary,
            bootstrap: f.peers,
            greptime: (!f.greptime.is_empty()).then_some(f.greptime),
            policy,
            yes: true,
        };
        let private = crate::PrivateJoin {
            check,
            private_ip,
            password: h.password,
            ui,
            require_mount: f.mount,
            extension: f.extension,
        };
        progress("Verifying admission, SSH and private connectivity");
        let joined = crate::enroll(args, &api, Some(private)).await;
        let _ = api.post("/api/v1/logout", &json!({})).await;
        joined?;
        return Ok(
            json!({"message":if check{"Server admission checked."}else{"Server joined and agent verified."}}),
        );
    }
    if f.mode != "install" {
        return Err("Select a task.".into());
    }
    let out = path(&f.output).ok_or("Choose a private recovery directory.")?;
    if !out.is_absolute() {
        return Err("Use an absolute path to the recovery directory.".into());
    }
    let resume = out.join("initial").exists();
    if resume != f.resume {
        return Err("The recovery directory and Resume option disagree. Check the original output path before proceeding.".into());
    }
    let mut save = public_profile(&f);
    let inv = Inventory {
        host: f
            .hosts
            .iter_mut()
            .map(Server::take_host)
            .collect::<Result<_>>()?,
    };
    let args = boot::Args {
        plan: path(&f.plan),
        inventory: PathBuf::new(),
        identity,
        binary: Some(binary),
        ui_archive: archive,
        out: out.clone(),
        root_password_file: None,
        owner_password_file: None,
        wireguard_port: f.port,
        require_data_mount: f.mount,
        policy,
        check,
        yes: !check,
    };
    let (plan, hash) = if args.plan.is_some() {
        boot::topology(&args, &inv)?
    } else {
        let plan = automatic_plan(&f.hosts, &inv.host, &f.first_cell)?;
        let hash = boot::digest(
            toml::to_string(&plan)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        );
        (plan, hash)
    };
    if let Some(first) = plan.servers.first() {
        save["cell"] = first.cell.clone().into();
        save["site"] = first.site.clone().into();
    }
    if !resume
        && (f.root.is_empty()
            || (plan.owner_public_key.is_none() && (f.owner.is_empty() || f.owner == f.root)))
    {
        return Err("Use distinct root and owner key passwords.".into());
    }
    for s in &plan.servers {
        progress(format!(
            "{} · {}/{} · {} · {}",
            s.id,
            s.cell,
            s.site,
            s.address,
            s.roles.join(", ")
        ));
    }
    let root = Zeroizing::new(f.root);
    let owner = Zeroizing::new(f.owner);
    let outcome = boot::provision(args, inv, Some((&root, &owner)), Some((plan, hash))).await;
    if !check && !resume && out.join("initial/plan.sha256").is_file() {
        use std::io::Write;
        if std::fs::File::create_new(out.join("setup-profile.json"))
            .and_then(|mut file| file.write_all(save.to_string().as_bytes()))
            .is_err()
        {
            progress(
                "Could not save the local setup profile. Keep the original host and network settings for recovery.",
            );
        }
    }
    outcome?;
    Ok(
        json!({"message":if check{"Preflight passed. Review the settings before installation."}else{"Agents and services verified. Back up the initial directory."},
        "recovery":out.join("initial"),"resume":resume}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(i: u8) -> Server {
        Server {
            server: format!("srv-{i}"),
            address: format!("192.0.2.{i}"),
            user: "root".into(),
            method: "password".into(),
            password: "synthetic secret".into(),
            pin: format!("SHA256:{}{i}", "a".repeat(42)),
            private_ip: format!("10.74.19.{i}"),
            site: format!("zone-{}", (i - 1) % 3 + 1),
            roles: if i <= 3 {
                vec!["worker".into(), "voter".into(), "entry".into()]
            } else {
                vec!["worker".into()]
            },
            ..Server::default()
        }
    }
    #[test]
    fn form_builds_three_sites_and_an_extra_worker() {
        let mut rows: Vec<_> = (1..=4).map(sample).collect();
        let hosts: Vec<_> = rows.iter_mut().map(|s| s.take_host().unwrap()).collect();
        let plan = automatic_plan(&rows, &hosts, "west").unwrap();
        assert_eq!(plan.cells[0].id, "west");
        assert_eq!(plan.servers[3].site, "zone-1");
        assert_eq!(plan.servers[3].roles, ["worker"]);
        assert_eq!(plan.servers[3].address, "10.74.19.4");
        boot::validate(&plan, Inventory { host: hosts }, true).unwrap();
    }
    #[test]
    fn resume_profile_keeps_only_operator_access() {
        let out = tempfile::tempdir().unwrap();
        let f = Form {
            hosts: vec![sample(1)],
            output: out.path().to_str().unwrap().into(),
            owner: "synthetic secret".into(),
            root: "synthetic secret".into(),
            ..Form::default()
        };
        let data = public_profile(&f);
        assert!(!data.to_string().contains("synthetic secret"));
        assert_eq!(data["hosts"][0]["method"], "operator");
        assert!(profile(out.path()).is_err());
        std::fs::create_dir(out.path().join("initial")).unwrap();
        std::fs::write(out.path().join("initial/plan.sha256"), "test").unwrap();
        std::fs::write(out.path().join("setup-profile.json"), data.to_string()).unwrap();
        let loaded = profile(out.path()).unwrap();
        assert_eq!(loaded["resume"], true);
        assert_eq!(loaded["hosts"][0]["user"], "celliary-admin");
    }
}
