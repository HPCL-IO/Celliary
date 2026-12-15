pub(crate) mod wizard;
use crate::genesis::{self, CombPlan, ServerPlan};
use crate::join::{self, Auth, Ssh};
use crate::{access, confirm, create_key_file, open_key_file, read_secret};
use celliary_agent::{
    config::AgentConfig,
    runtime::{read_key, write_key},
};
use celliary_core::crypto::KeyPair;
use russh::keys::PrivateKey;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(clap::Args)]
pub struct Args {
    #[arg(
        long,
        help = "Initial topology as for init. Omit for three hosts with WireGuard"
    )]
    plan: Option<PathBuf>,
    #[arg(
        long,
        help = "SSH endpoints and pinned host keys, indexed by server id"
    )]
    inventory: PathBuf,
    #[arg(
        long,
        help = "Existing admin SSH private key. With provider credentials, omit to create one in the output directory"
    )]
    identity: Option<PathBuf>,
    #[arg(long, help = "Linux executable. Defaults to this executable on Linux")]
    binary: Option<PathBuf>,
    #[arg(long, help = "Trusted panel tar.gz archive, index.html at its root")]
    ui_archive: Option<PathBuf>,
    #[arg(long, help = "Private local directory to create or resume")]
    out: PathBuf,
    #[arg(long)]
    root_password_file: Option<PathBuf>,
    #[arg(long)]
    owner_password_file: Option<PathBuf>,
    #[arg(long,help="Create a private WireGuard mesh on this UDP port before installing the agents",value_parser=clap::value_parser!(u16).range(1..))]
    wireguard_port: Option<u16>,
    #[arg(
        long,
        help = "Refuse to install or start without a separate data mount"
    )]
    require_data_mount: bool,
    #[command(flatten)]
    policy: join::Policy,
    #[arg(
        long,
        conflicts_with = "yes",
        help = "Validate the plan, SSH access and current routes without changing hosts"
    )]
    check: bool,
    #[arg(long, help = "Apply after preflight without interactive confirmation")]
    yes: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    host: Vec<Host>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    server: String,
    address: String,
    host_key: String,
    user: Option<String>,
    password_file: Option<PathBuf>,
    #[serde(skip)]
    password: Option<zeroize::Zeroizing<String>>,
    identity: Option<PathBuf>,
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}
fn parse<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    toml::from_str(&fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?)
        .map_err(|e| format!("{}: {e}", path.display()))
}
fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn validate(plan: &CombPlan, inv: Inventory, mesh: bool) -> Result<BTreeMap<String, Host>, String> {
    if plan.cells.is_empty() || plan.servers.is_empty() {
        return Err("the plan must contain cells and servers".into());
    }
    let mut keys = BTreeSet::new();
    let mut endpoints = BTreeSet::new();
    let mut hosts = BTreeMap::new();
    for h in inv.host {
        if !h.host_key.starts_with("SHA256:")
            || !keys.insert(h.host_key.clone())
            || !endpoints.insert(h.address.clone())
            || (h.identity.is_some() && h.password_file.is_some())
        {
            return Err(format!(
                "{}: expected a unique endpoint, pinned key and one login method",
                h.server
            ));
        }
        if mesh {
            endpoint(&h.address)?;
        }
        if hosts.insert(h.server.clone(), h).is_some() {
            return Err("duplicate inventory server".into());
        }
    }
    let mut private = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for s in &plan.servers {
        let ip = s
            .address
            .parse::<Ipv4Addr>()
            .map_err(|_| format!("{} needs a private IPv4 address", s.id))?;
        if !ip.is_private()
            || !private.insert(ip)
            || !ids.insert(&s.id)
            || s.public_key.is_some()
            || !hosts.contains_key(&s.id)
        {
            return Err(format!(
                "{}: expected a distinct private address and inventory record, without a preassigned node key",
                s.id
            ));
        }
    }
    if hosts.len() != plan.servers.len() {
        return Err("extra inventory hosts".into());
    }
    genesis::build(plan, &KeyPair::generate(), 1)?;
    Ok(hosts)
}

fn endpoint(address: &str) -> Result<Ipv4Addr, String> {
    address
        .parse()
        .or_else(|_| address.parse::<std::net::SocketAddrV4>().map(|v| *v.ip()))
        .map_err(|_| "WireGuard requires IPv4 SSH endpoints".into())
}

fn operator_key(
    args: &Args,
    hosts: &BTreeMap<String, Host>,
) -> Result<(Arc<PrivateKey>, Option<PathBuf>), String> {
    if let Some(path) = &args.identity {
        return Ok((join::identity(path)?, None));
    }
    let path = args.out.join("operator_ed25519");
    if path.exists() {
        return Ok((join::identity(&path)?, None));
    }
    if hosts
        .values()
        .any(|h| h.password_file.is_none() && h.identity.is_none() && h.password.is_none())
    {
        return Err("supply --identity or an initial key or password file for every server".into());
    }
    let key = PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)
        .map_err(|e| e.to_string())?;
    Ok((Arc::new(key), Some(path)))
}

fn persist_identity(path: &Path, key: &PrivateKey) -> Result<(), String> {
    use std::io::Write;
    let encoded = key
        .to_openssh(russh::keys::ssh_key::LineEnding::LF)
        .map_err(|e| e.to_string())?;
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.write_all(encoded.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())
}

async fn connect(h: &Host, key: &Arc<PrivateKey>) -> Result<Ssh, String> {
    if let Ok(ssh) = access::verify(&h.address, &h.host_key, key).await {
        return Ok(ssh);
    }
    let pw;
    let auth = if let Some(password) = &h.password {
        Auth::Password(password)
    } else if let Some(path) = &h.password_file {
        pw = read_secret("", Some(path))?;
        Auth::Password(&pw)
    } else if let Some(path) = &h.identity {
        Auth::Key(join::identity(path)?)
    } else {
        Auth::Key(key.clone())
    };
    let ssh = Ssh::connect(
        &h.address,
        h.user.as_deref().unwrap_or("root"),
        auth,
        Some(h.host_key.clone()),
    )
    .await?;
    ssh.must("test \"$(id -u)\" = 0", None).await?;
    Ok(ssh)
}

fn admin_key(path: &Path, password: Option<&Path>, entry: Option<&str>) -> Result<KeyPair, String> {
    if let Some(secret) = entry {
        if secret.is_empty() {
            return Err("Enter a password to protect the signing key.".into());
        }
        if path.exists() {
            let file =
                crate::KeyFile::from_json(&fs::read_to_string(path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            return file.unlock(Some(secret)).map_err(|e| e.to_string());
        }
        let key = KeyPair::generate();
        let sealed = crate::KeyFile::create(&key, Some(secret)).map_err(|e| e.to_string())?;
        write(path, sealed.to_json().as_bytes())?;
        return Ok(key);
    }
    if path.exists() {
        return open_key_file(path, password);
    }
    if let Some(p) = password
        && read_secret("", Some(p))?.is_empty()
    {
        return Err("empty key file password".into());
    }
    let k = KeyPair::generate();
    create_key_file(path, &k, password, false)?;
    Ok(k)
}

fn write(path: &Path, data: &[u8]) -> Result<(), String> {
    fs::write(path, data).map_err(|e| format!("{}: {e}", path.display()))
}

struct State {
    services: celliary_services::plan::CombPlan,
    anchor: String,
    dir: PathBuf,
    entries: usize,
}

#[cfg(test)]
fn state(args: &Args, plan: &mut CombPlan, hash: &str) -> Result<State, String> {
    initial_state(args, plan, hash, None)
}

fn initial_state(
    args: &Args,
    plan: &mut CombPlan,
    hash: &str,
    passwords: Option<(&str, &str)>,
) -> Result<State, String> {
    let dir = args.out.join("initial");
    if !dir.exists() {
        let tmp = args.out.join("preparing");
        fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let root = admin_key(
            &tmp.join("root.json"),
            args.root_password_file.as_deref(),
            passwords.map(|v| v.0),
        )?;
        if plan.owner_public_key.is_none() {
            let owner = admin_key(
                &tmp.join("owner.json"),
                args.owner_password_file.as_deref(),
                passwords.map(|v| v.1),
            )?;
            plan.owner_public_key = Some(owner.public_b64());
        }
        let genesis = genesis::build(
            plan,
            &root,
            celliary_core::hlc::TimeSource::now_ms(&celliary_core::hlc::SystemTime),
        )?;
        write(
            &tmp.join("genesis.json"),
            &serde_json::to_vec(&genesis.entries).map_err(|e| e.to_string())?,
        )?;
        write(&tmp.join("anchor"), root.public_b64().as_bytes())?;
        for (id, key) in genesis.server_keys {
            write_key(&tmp.join(format!("{id}.key")), &key)?;
        }
        write(&tmp.join("plan.sha256"), hash.as_bytes())?;
        fs::rename(tmp, &dir).map_err(|e| format!("cannot finalize local state: {e}"))?;
    }
    if read(&dir.join("plan.sha256"))? != hash.as_bytes() {
        return Err("plan changed, use the original plan to resume".into());
    }
    let anchor = fs::read_to_string(dir.join("anchor")).map_err(|e| e.to_string())?;
    let entries: Vec<celliary_core::Entry> =
        serde_json::from_slice(&read(&dir.join("genesis.json"))?).map_err(|e| e.to_string())?;
    let snapshot = celliary_core::CombState::replay(&entries);
    if entries.iter().any(|e| e.verify(&anchor).is_err())
        || !snapshot.rejected.is_empty()
        || snapshot
            .comb
            .as_ref()
            .is_none_or(|c| c.root_public != anchor)
    {
        return Err("invalid initial state".into());
    }
    for s in &plan.servers {
        let k = read_key(&dir.join(format!("{}.key", s.id)))?;
        if !snapshot
            .servers
            .iter()
            .any(|(id, v)| id.to_string() == s.id && v.public_key == k.public_b64())
        {
            return Err(format!(
                "{}: node key does not match the initial journal",
                s.id
            ));
        }
    }
    Ok(State {
        services: celliary_services::plan::build(&snapshot, &Default::default()),
        dir,
        anchor,
        entries: entries.len(),
    })
}

pub(crate) const PACKAGES: &str = r#"set -eu
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=l
missing=""
for pkg in ansible-core curl sudo podman iputils-ping wireguard-tools nftables ca-certificates; do
    if ! dpkg-query -W -f='${db:Status-Status}' "$pkg" 2>/dev/null | grep -qx installed; then missing="$missing $pkg"; fi
done
if test -n "$missing"; then
    apt-get -q update >/dev/null
    apt-get -y -q --no-remove --no-install-recommends install $missing >/dev/null
fi
command -v ansible-playbook podman curl >/dev/null
test -x /usr/lib/systemd/system-generators/podman-system-generator || { echo 'Podman needs Quadlet' >&2; exit 1; }
"#;

const WG_KEY: &str = r#"set -eu
umask 077
install -d -m 700 /etc/wireguard
cd /etc/wireguard
if ! test -s wg-mesh.key; then
    test ! -e wg-mesh.conf
    wg genkey > wg-mesh.key.tmp
    mv wg-mesh.key.tmp wg-mesh.key
fi
wg pubkey < wg-mesh.key
"#;

const WG_APPLY: &str = r#"set -eu
umask 077
cd /etc/wireguard
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
{ echo '[Interface]'; printf 'PrivateKey = '; cat wg-mesh.key; cat; } > "$tmp"
if test -e wg-mesh.conf; then
    cmp -s "$tmp" wg-mesh.conf || { echo 'refusing to overwrite a different wg-mesh.conf' >&2; exit 1; }
else
    install -m600 "$tmp" wg-mesh.conf
fi
systemctl enable --now wg-quick@wg-mesh
"#;

async fn mesh(
    plan: &CombPlan,
    hosts: &BTreeMap<String, Host>,
    nodes: &BTreeMap<String, Ssh>,
    port: u16,
) -> Result<(), String> {
    let mut keys = BTreeMap::new();
    for (id, ssh) in nodes {
        let key = ssh.must(WG_KEY, None).await?.trim().to_string();
        if key.len() != 44
            || !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
        {
            return Err(format!("{id}: invalid WireGuard public key"));
        }
        keys.insert(id, key);
    }
    for s in &plan.servers {
        let mut config = format!("Address = {}/32\nListenPort = {port}\n", s.address);
        for peer in &plan.servers {
            if peer.id != s.id {
                let ip = endpoint(&hosts[&peer.id].address)?;
                config.push_str(&format!("\n[Peer]\nPublicKey = {}\nAllowedIPs = {}/32\nEndpoint = {ip}:{port}\nPersistentKeepalive = 25\n",keys[&peer.id],peer.address));
            }
        }
        nodes[&s.id]
            .must(WG_APPLY, Some(config.as_bytes()))
            .await
            .map_err(|e| format!("{}: {e}", s.id))?;
    }
    Ok(())
}

fn unit(args: &Args, seed: bool) -> String {
    let mut u =
        join::agent_unit().replace("[Unit]\n", "[Unit]\nRequiresMountsFor=/var/lib/celliary\n");
    if args.require_data_mount {
        u = u.replace(
            "[Unit]\n",
            "[Unit]\nConditionPathIsMountPoint=/var/lib/celliary\n",
        )
    }
    if args.wireguard_port.is_some() {
        u = u.replace(
            "[Unit]\n",
            "[Unit]\nRequires=wg-quick@wg-mesh.service\nAfter=wg-quick@wg-mesh.service\n",
        );
    }
    if seed {
        u = u.replace(
            "agent.toml\n",
            "agent.toml --seed /etc/celliary/genesis.json\n",
        )
    }
    u
}

fn config(
    args: &Args,
    plan: &CombPlan,
    s: &ServerPlan,
    anchor: &str,
    services: &celliary_services::plan::CombPlan,
) -> AgentConfig {
    let mut cfg = AgentConfig {
        server: s.id.clone(),
        cell: s.cell.clone(),
        anchor: anchor.to_string(),
        key_file: "/var/lib/celliary/node.key".into(),
        data_dir: "/var/lib/celliary".into(),
        listen: format!("{}:7401", s.address),
        panel_listen: s
            .roles
            .iter()
            .any(|r| r == "voter")
            .then(|| "127.0.0.1:7400".into()),
        ui_dir: Some("/usr/local/share/celliary/ui".into()),
        bootstrap: plan
            .servers
            .iter()
            .filter(|v| v.id != s.id)
            .map(|v| v.address.clone())
            .collect(),
        greptime: plan
            .servers
            .iter()
            .filter(|v| v.cell == s.cell && runs_greptime(services, &v.id))
            .min_by_key(|v| &v.id)
            .map(|v| format!("http://{}:4000", v.address)),
        repair_clock: true,
        ..AgentConfig::defaults()
    };
    cfg.net.enabled = false;
    access::configure(&mut cfg, args.policy.ssh_policy);
    cfg
}

async fn upload(ssh: &Ssh, path: &str, mode: &str, bytes: &[u8]) -> Result<bool, String> {
    let sum = digest(bytes);
    let dest = join::shell_quote(path);
    let check = format!("test -f {dest} && test \"$(sha256sum {dest} | cut -d' ' -f1)\" = {sum}");
    if ssh.run(&check, None).await?.status == 0 {
        ssh.must(&format!("chmod {mode} {dest}"), None).await?;
        return Ok(false);
    }
    let script = format!(
        r#"set -eu
umask 077
tmp=$(mktemp {dest}.XXXXXXXX)
trap 'rm -f "$tmp"' EXIT
cat > "$tmp"
test "$(sha256sum "$tmp" | cut -d' ' -f1)" = {sum}
chmod {mode} "$tmp"
mv -fT "$tmp" {dest}"#
    );
    ssh.must(&script, Some(bytes)).await?;
    Ok(true)
}

const UI: &str = r#"set -eu
cd /usr/local/share/celliary
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
tar -xzf panel.tar.gz --no-same-owner --no-same-permissions -C "$tmp"
test -f "$tmp/index.html"
test -z "$(find "$tmp" ! -type f ! -type d -print -quit)"
install -d -m755 ui
cp -R "$tmp/." ui/
sha256sum panel.tar.gz > panel.sha256
"#;

async fn health(ssh: &Ssh, server: &ServerPlan, min_entries: usize) -> Result<(), String> {
    check_health(ssh, &server.id, &server.cell, &server.address, min_entries).await
}

pub(crate) async fn check_health(
    ssh: &Ssh,
    id: &str,
    cell: &str,
    address: &str,
    min_entries: usize,
) -> Result<(), String> {
    let cmd = format!(
        "curl --noproxy '*' -fsS --max-time 3 http://{}:7401/agent/v1/health",
        address
    );
    for _ in 0..40 {
        let out = ssh.run(&cmd, None).await?;
        if out.status == 0
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&out.stdout)
            && v["server"] == id
            && v["cell"] == cell
            && v["ok"] == true
            && v["entries"].as_u64().unwrap_or(0) >= min_entries as u64
        {
            println!("{}: agent {}, {} entries", id, v["version"], v["entries"]);
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
    Err(format!(
        "{}: agent not ready or journal incomplete, inspect journalctl -u celliary-agent",
        id
    ))
}

pub(crate) async fn install_ui(ssh: &Ssh, ui: &[u8]) -> Result<(), String> {
    ssh.must("install -d -m755 /usr/local/share/celliary", None)
        .await?;
    upload(ssh, "/usr/local/share/celliary/panel.tar.gz", "600", ui).await?;
    if ssh.run("cd /usr/local/share/celliary && test -s ui/index.html && sha256sum --check --status panel.sha256",None).await?.status!=0 {ssh.must(UI,None).await?;}
    Ok(())
}

struct Install<'a> {
    args: &'a Args,
    plan: &'a CombPlan,
    local: &'a State,
    binary: &'a [u8],
    ui: Option<&'a [u8]>,
}
impl Install<'_> {
    async fn node(&self, ssh: &Ssh, s: &ServerPlan, first: bool) -> Result<(), String> {
        let cfg = config(
            self.args,
            self.plan,
            s,
            &self.local.anchor,
            &self.local.services,
        );
        ssh.must("set -eu; install -d -m755 /etc/celliary /usr/local/bin /usr/local/share/celliary; mkdir -p /var/lib/celliary",None).await?;
        let key = read(&self.local.dir.join(format!("{}.key", s.id)))?;
        upload(ssh, "/var/lib/celliary/node.key", "600", &key).await?;
        let mut changed = upload(ssh, "/usr/local/bin/celliary", "755", self.binary).await?;
        ssh.must("/usr/local/bin/celliary --version", None).await?;
        if let Some(ui) = self.ui
            && cfg.panel_listen.is_some()
        {
            install_ui(ssh, ui).await?;
        }
        changed |= upload(
            ssh,
            "/etc/celliary/agent.toml",
            "600",
            cfg.to_toml().as_bytes(),
        )
        .await?;
        let seed = first && ssh.run("test -f /etc/celliary/seeded", None).await?.status != 0;
        if seed {
            upload(
                ssh,
                "/etc/celliary/genesis.json",
                "600",
                &read(&self.local.dir.join("genesis.json"))?,
            )
            .await?;
        }
        let service = "/etc/systemd/system/celliary-agent.service";
        changed |= upload(ssh, service, "644", unit(self.args, seed).as_bytes()).await?;
        ssh.must(
            "systemctl daemon-reload && systemctl enable celliary-agent",
            None,
        )
        .await?;
        ssh.must(
            if changed {
                "systemctl restart celliary-agent"
            } else {
                "systemctl start celliary-agent"
            },
            None,
        )
        .await?;
        health(ssh, s, self.local.entries).await?;
        if seed {
            upload(ssh, service, "644", unit(self.args, false).as_bytes()).await?;
            ssh.must("systemctl daemon-reload && touch /etc/celliary/seeded && rm -f /etc/celliary/genesis.json",None).await?;
        }
        Ok(())
    }
}

async fn rtts(
    plan: &CombPlan,
    hosts: &BTreeMap<String, Host>,
    nodes: &BTreeMap<String, Ssh>,
    external: bool,
    limit: f64,
) -> Result<(), String> {
    for s in &plan.servers {
        wizard::progress(format!("{} · measuring same-cell routes", s.id));
        let peers: Vec<_> = plan
            .servers
            .iter()
            .filter(|p| p.cell == s.cell && p.id != s.id)
            .map(|p| {
                if external {
                    hosts[&p.id].address.clone()
                } else {
                    p.address.clone()
                }
            })
            .collect();
        join::check_rtt(&nodes[&s.id], &peers, limit).await?;
    }
    Ok(())
}

pub async fn run(args: Args) -> Result<(), String> {
    let inv: Inventory = parse(&args.inventory)?;
    provision(args, inv, None, None).await
}

async fn provision(
    args: Args,
    inv: Inventory,
    passwords: Option<(&str, &str)>,
    prepared: Option<(CombPlan, String)>,
) -> Result<(), String> {
    let (mut plan, hash) = match prepared {
        Some(p) => p,
        None => topology(&args, &inv)?,
    };
    let hosts = validate(&plan, inv, args.wireguard_port.is_some())?;
    let (key, save_identity) = operator_key(&args, &hosts)?;
    let ui = args.ui_archive.as_deref().map(read).transpose()?;
    let binary = match &args.binary {
        Some(p) => read(p)?,
        None if args.check => vec![],
        None if cfg!(target_os = "linux") => {
            read(&std::env::current_exe().map_err(|e| e.to_string())?)?
        }
        _ => return Err("supply --binary built for the target Linux servers".into()),
    };
    if (!args.check || args.binary.is_some()) && !binary.starts_with(b"\x7fELF") {
        return Err("expected a Linux ELF binary".into());
    }
    let initial = args.out.join("initial");
    if initial.exists() && read(&initial.join("plan.sha256"))? != hash.as_bytes() {
        return Err("initial plan differs from the saved plan".into());
    }
    let mut nodes = BTreeMap::new();
    for s in &mut plan.servers {
        wizard::progress(format!("Checking SSH and host requirements · {}", s.id));
        let h = &hosts[&s.id];
        let ssh = connect(h, &key)
            .await
            .map_err(|e| format!("{}: {e}", s.id))?;
        let facts = join::parse_facts(&ssh.must(join::FACTS, None).await?)?;
        wizard::progress(format!(
            "{} · {} · {} CPU · {} MiB · {} GiB",
            s.id, facts.os, facts.cpu, facts.memory_mb, facts.disk_gb
        ));
        s.os = facts.os;
        s.cpu = facts.cpu;
        s.memory_mb = facts.memory_mb;
        s.disk_gb = facts.disk_gb;
        if args.require_data_mount {
            ssh.must("mountpoint -q /var/lib/celliary", None).await?;
        }
        ssh.must(
            "test -d /run/systemd/system && command -v apt-get >/dev/null",
            None,
        )
        .await?;
        if args.wireguard_port.is_some() {
            ssh.must(
                "test ! -e /etc/wireguard/wg-mesh.conf || test -s /etc/wireguard/wg-mesh.key",
                None,
            )
            .await?;
        } else {
            ssh.must(
                &format!("ip -4 -o address show | grep -Fq ' {}/'", s.address),
                None,
            )
            .await?;
        }
        let existing=ssh.must("if test -f /var/lib/celliary/node.key; then sha256sum /var/lib/celliary/node.key | cut -d' ' -f1; elif test -e /etc/celliary/agent.toml || test -e /var/lib/celliary/journal.redb || test -e /etc/systemd/system/celliary-agent.service; then echo conflict; fi",None).await?;
        if !existing.is_empty()
            && (!initial.exists()
                || existing.trim() != digest(&read(&initial.join(format!("{}.key", s.id)))?))
        {
            return Err(format!(
                "{}: refusing to overwrite another installation",
                s.id
            ));
        }
        nodes.insert(s.id.clone(), ssh);
    }
    println!(
        "SSH policy {:?}, RTT limit {} ms",
        args.policy.ssh_policy, args.policy.max_rtt_ms
    );
    if args.check {
        if args.wireguard_port.is_some() {
            println!(
                "Checking transport endpoints only. The private paths will be tested after mesh setup."
            )
        }
        return rtts(
            &plan,
            &hosts,
            &nodes,
            args.wireguard_port.is_some(),
            args.policy.max_rtt_ms,
        )
        .await;
    }
    if !args.yes
        && !confirm(
            "Install packages, configure the network and admin access, and start the agents?",
        )?
    {
        return Err("cancelled".into());
    }
    wizard::progress("Preparing the signed journal and recovery keys");
    let local = initial_state(&args, &mut plan, &hash, passwords)?;
    if let Some(path) = save_identity {
        persist_identity(&path, &key)?;
        println!(
            "Keep the generated operator SSH key private: {}",
            path.display()
        );
    }
    for (id, ssh) in &nodes {
        wizard::progress(format!("{id} · checking packages"));
        ssh.must(PACKAGES, None)
            .await
            .map_err(|e| format!("{id}: {e}"))?;
    }
    if let Some(port) = args.wireguard_port {
        wizard::progress("Configuring WireGuard");
        mesh(&plan, &hosts, &nodes, port).await?;
    }
    rtts(&plan, &hosts, &nodes, false, args.policy.max_rtt_ms).await?;
    let install = Install {
        args: &args,
        plan: &plan,
        local: &local,
        binary: &binary,
        ui: ui.as_deref(),
    };
    for (i, s) in plan.servers.iter().enumerate() {
        let ssh = &nodes[&s.id];
        wizard::progress(format!("Installing agent and verifying SSH · {}", s.id));
        access::prepare(ssh, &hosts[&s.id].address, &key, args.policy.ssh_policy).await?;
        install
            .node(ssh, s, i == 0)
            .await
            .map_err(|e| format!("{}: {e}", s.id))?;
    }
    for s in &plan.servers {
        wizard::progress(format!("Checking journal and data services · {}", s.id));
        verify_base(&nodes[&s.id], &s.id).await?;
        access::verify(&hosts[&s.id].address, &hosts[&s.id].host_key, &key).await?;
        health(&nodes[&s.id], s, local.entries).await?;
        verify_services(&nodes[&s.id], s, &local.services).await?;
    }
    println!(
        "Agents ready. Keep {} private and back it up. Voter panels listen on 127.0.0.1:7400.",
        local.dir.display()
    );
    Ok(())
}

fn topology(args: &Args, inv: &Inventory) -> Result<(CombPlan, String), String> {
    if let Some(path) = &args.plan {
        return Ok((parse(path)?, digest(&read(path)?)));
    }
    if inv.host.len() != 3 || args.wireguard_port.is_none() {
        return Err(
            "without --plan provide three hosts and --wireguard-port, one host per site".into(),
        );
    }
    let plan = automatic(&inv.host);
    let hash = digest(
        toml::to_string(&plan)
            .map_err(|e| e.to_string())?
            .as_bytes(),
    );
    Ok((plan, hash))
}

fn automatic(hosts: &[Host]) -> CombPlan {
    let mut sites = Vec::new();
    let mut servers = Vec::new();
    for (i, h) in hosts.iter().enumerate() {
        let site = format!("site-{}", i + 1);
        sites.push(genesis::SitePlan {
            id: site.clone(),
            city: "Unknown".into(),
            lat: 0.,
            lon: 0.,
        });
        let mut roles = vec!["voter".to_string(), "worker".to_string()];
        if i < 2 {
            roles.push("entry".into())
        }
        servers.push(ServerPlan {
            id: h.server.clone(),
            site,
            cell: "first".into(),
            address: format!("10.74.19.{}", i + 1),
            roles,
            public_key: None,
            os: String::new(),
            cpu: 0,
            memory_mb: 0,
            disk_gb: 0,
        });
    }
    CombPlan {
        comb: "initial".into(),
        name: "First comb".into(),
        owner: "owner".into(),
        owner_name: "Owner".into(),
        owner_public_key: None,
        cells: vec![genesis::CellPlan {
            id: "first".into(),
            name: "First cell".into(),
            zone: "local".into(),
            city: "Unknown".into(),
            lat: 0.,
            lon: 0.,
            guardians: vec![],
            sites,
        }],
        servers,
    }
}

fn runs_greptime(services: &celliary_services::plan::CombPlan, id: &str) -> bool {
    services
        .greptime
        .values()
        .any(|g| g.servers.iter().any(|n| n.as_str() == id))
}

fn base_flows_present(text: &str) -> bool {
    let Ok(result) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let Some(rows) = result["output"][0]["records"]["rows"].as_array() else {
        return false;
    };
    celliary_obs::FLOWS[..4]
        .iter()
        .all(|flow| rows.iter().any(|row| row[0] == *flow))
}

async fn verify_services(
    ssh: &Ssh,
    server: &ServerPlan,
    services: &celliary_services::plan::CombPlan,
) -> Result<(), String> {
    let mut checks = Vec::new();
    if services
        .etcd
        .values()
        .flatten()
        .any(|v| v.as_str() == server.id)
    {
        checks.push(("etcd","podman exec celliary-services-etcd /usr/local/bin/etcdctl endpoint health --cluster >/dev/null 2>&1"));
    }
    if server.roles.iter().any(|v| v == "voter") {
        checks.push(("OpenBao","curl --noproxy '*' --max-time 4 -kfSs 'https://127.0.0.1:8200/v1/sys/health?standbyok=true' >/dev/null"));
    }
    if runs_greptime(services, &server.id) {
        checks.push(("GreptimeDB","curl --noproxy '*' --max-time 4 -fsS http://127.0.0.1:4000/health >/dev/null && curl --noproxy '*' --max-time 4 -fsS http://127.0.0.1:4012/health >/dev/null"));
    }
    if checks.is_empty() {
        return Ok(());
    }
    let script = checks
        .iter()
        .map(|(service, check)| format!("{check} || echo {service}"))
        .collect::<Vec<_>>()
        .join("\n");
    let verify_flows = r#"curl --noproxy '*' --max-time 8 -fsSG --data-urlencode 'sql=SHOW FLOWS' 'http://127.0.0.1:4000/v1/sql?db=celliary'"#;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        let mut pending = ssh.must(&script, None).await?;
        if pending.is_empty() && runs_greptime(services, &server.id) {
            let response = ssh.run(verify_flows, None).await?;
            if !base_flows_present(&response.stdout) {
                pending = "GreptimeDB base flows".into()
            }
        }
        if pending.is_empty() {
            println!("{}: planned data services ready", server.id);
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "{}: services not ready: {}",
                server.id,
                pending.split_whitespace().collect::<Vec<_>>().join(", ")
            ));
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

async fn verify_base(ssh: &Ssh, id: &str) -> Result<(), String> {
    let report = "/var/lib/celliary/ops/ansible-last.json";
    let command = format!("test -s {report} && cat {report}");
    for _ in 0..100 {
        let result = ssh.run(&command, None).await?;
        if result.status == 0 {
            let data: serde_json::Value =
                serde_json::from_str(&result.stdout).map_err(|e| e.to_string())?;
            if data["ok"] == true {
                println!("{id}: base playbook succeeded");
                return Ok(());
            }
            return Err(format!("{id}: base playbook failed, inspect {report}"));
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
    Err(format!(
        "{id}: base playbook still pending, inspect {report}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn args(dir: &Path) -> Args {
        let cli = crate::Cli::try_parse_from([
            "celliary",
            "bootstrap",
            "--identity",
            "id",
            "--inventory",
            "inventory.toml",
            "--out",
            dir.to_str().unwrap(),
            "--wireguard-port",
            "51970",
            "--require-data-mount",
        ])
        .unwrap();
        let crate::Command::Bootstrap(a) = cli.command else {
            unreachable!()
        };
        a
    }
    fn inventory() -> Inventory {
        Inventory {
            host: (1..=3)
                .map(|i| Host {
                    server: format!("host-{i}"),
                    address: format!("192.0.2.{i}:22"),
                    host_key: format!("SHA256:key{i}"),
                    identity: None,
                    user: None,
                    password_file: None,
                    password: None,
                })
                .collect(),
        }
    }
    #[test]
    fn readiness_includes_log_masking_even_without_traces() {
        let mut rows = celliary_obs::FLOWS[..4]
            .iter()
            .map(|name| vec![*name])
            .collect::<Vec<_>>();
        let report = |items: &[Vec<&str>]| {
            serde_json::json!({"output":[{"records":{"rows":items}}]}).to_string()
        };
        assert!(base_flows_present(&report(&rows)));
        rows.pop();
        assert!(!base_flows_present(&report(&rows)));
        assert!(!base_flows_present("not a response"));
    }

    #[test]
    fn provider_credentials_generate_one_admin_identity_only_on_apply() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = args(dir.path());
        a.identity = None;
        let (p, _) = topology(&a, &inventory()).unwrap();
        let mut hosts = validate(&p, inventory(), true).unwrap();
        assert!(operator_key(&a, &hosts).is_err());
        for h in hosts.values_mut() {
            h.password_file = Some("provider.pass".into())
        }
        let (key, path) = operator_key(&a, &hosts).unwrap();
        let path = path.unwrap();
        assert!(!path.exists());
        persist_identity(&path, &key).unwrap();
        assert!(persist_identity(&path, &key).is_err());
        let (other, new_path) = operator_key(&a, &hosts).unwrap();
        assert!(new_path.is_none());
        assert_eq!(key.public_key(), other.public_key());
    }

    #[test]
    fn defaults_bind_privately_and_guard_mount_and_mesh() {
        let a = args(Path::new("private"));
        let (p, _) = topology(&a, &inventory()).unwrap();
        validate(&p, inventory(), true).unwrap();
        let c = config(&a, &p, &p.servers[0], "public", &Default::default());
        assert_eq!(c.listen, "10.74.19.1:7401");
        assert_eq!(c.panel_listen.as_deref(), Some("127.0.0.1:7400"));
        assert_eq!(c.bootstrap.len(), 2);
        assert!(!c.apply_firewall);
        assert_eq!(a.policy.max_rtt_ms, 5.);
        assert_eq!(a.policy.ssh_policy, join::SshPolicy::KeysOnly);
        let unit_text = unit(&a, true);
        for part in [
            "ConditionPathIsMountPoint=/var/lib/celliary",
            "Requires=wg-quick@wg-mesh.service",
            "--seed /etc/celliary/genesis.json",
        ] {
            assert!(unit_text.contains(part))
        }
        assert!(!unit(&a, false).contains("--seed"));
    }
    #[test]
    fn refuses_ambiguous_hosts_and_public_interfaces() {
        let a = args(Path::new("private"));
        let (mut p, _) = topology(&a, &inventory()).unwrap();
        let mut inv = inventory();
        inv.host[1].host_key = inv.host[0].host_key.clone();
        assert!(validate(&p, inv, true).is_err());
        let mut inv = inventory();
        inv.host[2].server = inv.host[0].server.clone();
        assert!(validate(&p, inv, true).is_err());
        let mut inv = inventory();
        inv.host.remove(0);
        assert!(validate(&p, inv, true).is_err());
        p.servers[0].address = "203.0.113.1".into();
        assert!(validate(&p, inventory(), true).is_err());
    }
    #[test]
    fn resuming_reuses_the_signed_journal_and_fails_on_key_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = args(dir.path());
        let pw = dir.path().join("test.pass");
        write(&pw, b"test bootstrap password").unwrap();
        a.root_password_file = Some(pw.clone());
        a.owner_password_file = Some(pw);
        let (mut p, hash) = topology(&a, &inventory()).unwrap();
        let first = state(&a, &mut p, &hash).unwrap();
        let original = read(&first.dir.join("genesis.json")).unwrap();
        assert_eq!(
            p.servers
                .iter()
                .filter(|v| runs_greptime(&first.services, &v.id))
                .count(),
            2
        );
        for node in &p.servers {
            let cfg = config(&a, &p, node, &first.anchor, &first.services);
            assert!(
                p.servers
                    .iter()
                    .any(|v| runs_greptime(&first.services, &v.id)
                        && cfg.greptime == Some(format!("http://{}:4000", v.address)))
            );
        }
        let again = state(&a, &mut p, &hash).unwrap();
        assert_eq!(again.anchor, first.anchor);
        assert_eq!(read(&again.dir.join("genesis.json")).unwrap(), original);
        assert!(state(&a, &mut p, "other").is_err());
        write_key(&again.dir.join("host-2.key"), &KeyPair::generate()).unwrap();
        assert!(state(&a, &mut p, &hash).is_err());
    }
}
