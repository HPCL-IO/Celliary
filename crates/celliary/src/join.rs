use clap::ValueEnum;
use russh::ChannelMsg;
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SshPolicy {
    KeysOnly,
    Preserve,
}

#[derive(clap::Args, Clone, Debug)]
pub struct Policy {
    #[arg(long, default_value="5", value_parser = rtt_limit, help="Maximum mean round trip inside a cell in milliseconds")]
    pub max_rtt_ms: f64,
    #[arg(
        long,
        value_enum,
        default_value = "keys-only",
        help = "Verify admin access and disable password and root login, or leave SSH settings unchanged"
    )]
    pub ssh_policy: SshPolicy,
}

fn rtt_limit(text: &str) -> Result<f64, String> {
    text.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| "expected a finite positive RTT in milliseconds".into())
}

pub fn identity(path: &Path) -> Result<Arc<PrivateKey>, String> {
    russh::keys::load_secret_key(path, None)
        .map(Arc::new)
        .map_err(|e| format!("cannot read SSH identity {}: {e}", path.display()))
}

pub enum Auth<'a> {
    Password(&'a str),
    Key(Arc<PrivateKey>),
}

use russh::client::{self, Handle};
use russh::keys::ssh_key::HashAlg;
use std::sync::Arc;
use std::sync::Mutex;

#[derive(Debug)]
pub struct Facts {
    pub os: String,
    pub cpu: u32,
    pub memory_mb: u64,
    pub disk_gb: u64,
    pub virt: String,
}

pub fn parse_facts(text: &str) -> Result<Facts, String> {
    let mut id = String::new();
    let mut version = String::new();
    let mut cpu = 0;
    let mut memory_mb = 0;
    let mut disk_gb = 0;
    let mut virt = String::from("none");
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("ID=") {
            id = v.trim_matches('"').to_string();
        } else if let Some(v) = line.strip_prefix("VERSION_ID=") {
            version = v.trim_matches('"').to_string();
        } else if let Some(v) = line.strip_prefix("cpu=") {
            cpu = v.parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("memory_kb=") {
            memory_mb = v.parse::<u64>().unwrap_or(0) / 1024;
        } else if let Some(v) = line.strip_prefix("disk_kb=") {
            disk_gb = v.parse::<u64>().unwrap_or(0) / (1024 * 1024);
        } else if let Some(v) = line.strip_prefix("virt=") {
            virt = v.to_string();
        }
    }
    let os = format!("{id}-{version}");
    let supported = matches!(
        (id.as_str(), version.as_str()),
        ("debian", "13") | ("ubuntu", "24.04")
    );
    if !supported {
        return Err(format!(
            "{os} is not supported; use Debian 13 or Ubuntu 24.04"
        ));
    }
    if cpu < 2 || memory_mb < 1_900 || disk_gb < 20 {
        return Err(format!(
            "too small: {cpu} CPU, {memory_mb} MB memory, {disk_gb} GB disk; at least 2 CPU, 2 GB and 20 GB are needed"
        ));
    }
    Ok(Facts {
        os,
        cpu,
        memory_mb,
        disk_gb,
        virt,
    })
}

pub const FACTS: &str = "cat /etc/os-release; echo cpu=$(nproc); echo memory_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo); echo disk_kb=$(df -k --output=size $(if test -d /var/lib/celliary; then echo /var/lib/celliary; else echo /; fi) | tail -1 | tr -d ' '); echo virt=$(systemd-detect-virt 2>/dev/null || echo none)";

struct Trust {
    fingerprint: Arc<Mutex<Option<String>>>,
    expected: Option<String>,
}

impl client::Handler for Trust {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = match key {
            russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } => {
                key.fingerprint(HashAlg::Sha256).to_string()
            }
            russh::keys::PublicKeyOrCertificate::Certificate(c) => {
                c.public_key().fingerprint(HashAlg::Sha256).to_string()
            }
        };
        *self.fingerprint.lock().expect("fingerprint lock") = Some(fp.clone());
        Ok(self.expected.as_ref().is_none_or(|e| e == &fp))
    }
}

pub struct Ssh {
    handle: Handle<Trust>,
    sudo: bool,
    pub fingerprint: String,
}

pub struct Output {
    pub status: u32,
    pub stdout: String,
    pub stderr: String,
}

impl Ssh {
    pub async fn forward_panel(&self, stream: &mut tokio::net::TcpStream) -> Result<(), String> {
        let mut channel = self
            .handle
            .channel_open_direct_tcpip("127.0.0.1", 7400, "127.0.0.1", 0)
            .await
            .map_err(|e| e.to_string())?
            .into_stream();
        tokio::io::copy_bidirectional(stream, &mut channel)
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub async fn fingerprint(address: &str) -> Result<String, String> {
        let target = if address.contains(':') {
            address.to_string()
        } else {
            format!("{address}:22")
        };
        let fp = Arc::new(Mutex::new(None));
        let trust = Trust {
            fingerprint: fp.clone(),
            expected: Some(String::new()),
        };
        let _ = tokio::time::timeout(
            Duration::from_secs(15),
            client::connect(Arc::new(client::Config::default()), target, trust),
        )
        .await;
        fp.lock()
            .expect("fingerprint lock")
            .clone()
            .ok_or_else(|| "No SSH host key received. Check the address and port.".into())
    }

    pub async fn connect(
        address: &str,
        user: &str,
        auth: Auth<'_>,
        expected: Option<String>,
    ) -> Result<Self, String> {
        let target = if address.contains(':')
            && !address.starts_with('[')
            && address.matches(':').count() == 1
        {
            address.to_string()
        } else {
            format!("{address}:22")
        };
        let fingerprint = Arc::new(Mutex::new(None));
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(Duration::from_secs(300)),
            keepalive_interval: Some(Duration::from_secs(15)),
            ..Default::default()
        });
        let mut handle = tokio::time::timeout(
            Duration::from_secs(20),
            client::connect(
                config,
                target.as_str(),
                Trust {
                    fingerprint: fingerprint.clone(),
                    expected,
                },
            ),
        )
        .await
        .map_err(|_| format!("timeout connecting to {target}"))?
        .map_err(|e| format!("cannot connect to {target}: {e}"))?;
        let result = match auth {
            Auth::Password(pw) => handle.authenticate_password(user, pw).await,
            Auth::Key(key) => {
                let alg = handle
                    .best_supported_rsa_hash()
                    .await
                    .map_err(|e| e.to_string())?
                    .flatten();
                handle
                    .authenticate_publickey(user, PrivateKeyWithHashAlg::new(key, alg))
                    .await
            }
        }
        .map_err(|e| format!("login failed: {e}"))?;
        if !matches!(result, russh::client::AuthResult::Success) {
            return Err(format!("the server refused login as {user}"));
        }
        let fp = fingerprint
            .lock()
            .expect("fingerprint lock")
            .clone()
            .unwrap_or_default();
        Ok(Self {
            handle,
            sudo: user != "root",
            fingerprint: fp,
        })
    }

    pub async fn run(&self, command: &str, input: Option<&[u8]>) -> Result<Output, String> {
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .map_err(|e| e.to_string())?;
        let command = if self.sudo {
            format!("sudo -n -- /bin/bash -c {}", shell_quote(command))
        } else {
            format!("/bin/bash -c {}", shell_quote(command))
        };
        channel
            .exec(true, command.as_str())
            .await
            .map_err(|e| e.to_string())?;
        if let Some(data) = input {
            channel.data(data).await.map_err(|e| e.to_string())?;
        }
        channel.eof().await.map_err(|e| e.to_string())?;
        let mut out = Output {
            status: 255,
            stdout: String::new(),
            stderr: String::new(),
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => out.status = exit_status,
                _ => {}
            }
        }
        out.stdout = String::from_utf8_lossy(&stdout).into_owned();
        out.stderr = String::from_utf8_lossy(&stderr).into_owned();
        Ok(out)
    }

    pub async fn must(&self, command: &str, input: Option<&[u8]>) -> Result<String, String> {
        let out = self.run(command, input).await?;
        if out.status == 0 {
            Ok(out.stdout)
        } else {
            Err(format!(
                "`{}` failed ({}): {}",
                command.chars().take(60).collect::<String>(),
                out.status,
                out.stderr.trim()
            ))
        }
    }
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn agent_unit() -> &'static str {
    "[Unit]\nDescription=Celliary agent\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\nExecStart=/usr/local/bin/celliary agent --config /etc/celliary/agent.toml\nRestart=always\nRestartSec=3\nLimitNOFILE=65536\n\n[Install]\nWantedBy=multi-user.target\n"
}

pub const BASE_PACKAGES: &[&str] = &["ansible-core"];

pub fn install_packages() -> String {
    let list = BASE_PACKAGES.join(" ");
    format!(
        "export DEBIAN_FRONTEND=noninteractive; command -v ansible-playbook >/dev/null 2>&1 || {{ apt-get update -qq && apt-get install -y -qq --no-install-recommends {list} >/dev/null; }} && ansible-playbook --version | head -1"
    )
}

pub async fn check_rtt(ssh: &Ssh, peers: &[String], limit: f64) -> Result<(), String> {
    if peers.is_empty() {
        return Ok(());
    }
    let rows = parse_rtt(&ssh.must(&rtt_check(peers), None).await?);
    if rows.len() != peers.len() {
        return Err("incomplete RTT readings".into());
    }
    for (peer, reading) in rows {
        let ms = reading
            .ok_or_else(|| format!("no ping reply from {peer}, check routing and iputils-ping"))?;
        if !ms.is_finite() || ms < 0. || ms > limit {
            return Err(format!(
                "mean round trip to {peer} is {ms:.3} ms, limit {limit} ms"
            ));
        }
        crate::bootstrap::wizard::progress(format!("{peer} · {ms:.3} ms (limit {limit} ms)"));
    }
    Ok(())
}

pub fn rtt_check(peers: &[String]) -> String {
    let list: Vec<String> = peers
        .iter()
        .map(|p| shell_quote(p.split(':').next().unwrap_or(p)))
        .collect();
    format!(
        "for p in {}; do echo \"$p $(LC_ALL=C ping -c 5 -i 0.2 -w 8 -q -- \"$p\" 2>/dev/null | awk -F/ '/^rtt|^round-trip/ {{print $5}}')\"; done",
        list.join(" ")
    )
}

pub fn parse_rtt(text: &str) -> Vec<(String, Option<f64>)> {
    text.lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let host = it.next()?.to_string();
            Some((host, it.next().and_then(|v| v.parse().ok())))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_package_step_installs_ansible_core_once() {
        let cmd = install_packages();
        assert!(cmd.contains("apt-get install -y -qq --no-install-recommends ansible-core"));
        assert!(cmd.starts_with("export DEBIAN_FRONTEND=noninteractive;"));
        assert!(cmd.contains("command -v ansible-playbook >/dev/null 2>&1 ||"));
    }

    #[test]
    #[ignore = "needs Podman and network access for apt; run with cargo test -p celliary join -- --ignored"]
    fn the_package_step_installs_ansible_core_on_debian_and_ubuntu() {
        for image in [
            "docker.io/library/debian:trixie",
            "docker.io/library/ubuntu:24.04",
        ] {
            let run = |cmd: &str| {
                std::process::Command::new("podman")
                    .args(["run", "--rm", image, "sh", "-c", cmd])
                    .output()
                    .unwrap()
            };
            let twice = format!("{} && {}", install_packages(), install_packages());
            let out = run(&twice);
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "{image}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                text.lines()
                    .filter(|l| l.starts_with("ansible-playbook"))
                    .count(),
                2,
                "{image}: {text}"
            );
        }
    }

    #[test]
    fn facts_accept_supported_systems_only() {
        let ok =
            "ID=debian\nVERSION_ID=\"13\"\ncpu=4\nmemory_kb=8000000\ndisk_kb=104857600\nvirt=kvm\n";
        let f = parse_facts(ok).unwrap();
        assert_eq!(
            (f.os.as_str(), f.cpu, f.disk_gb, f.virt.as_str()),
            ("debian-13", 4, 100, "kvm")
        );
        assert!(
            parse_facts(&ok.replace("debian", "centos"))
                .unwrap_err()
                .contains("not supported")
        );
        assert!(
            parse_facts(&ok.replace("cpu=4", "cpu=1"))
                .unwrap_err()
                .contains("too small")
        );
        assert!(
            parse_facts(
                "ID=ubuntu\nVERSION_ID=\"24.04\"\ncpu=2\nmemory_kb=2000000\ndisk_kb=30000000\n"
            )
            .is_ok()
        );
    }

    #[test]
    fn rtt_setting() {
        for bad in ["NaN", "inf", "0", "-5", ""] {
            assert!(rtt_limit(bad).is_err())
        }
        assert_eq!(rtt_limit("8.25").unwrap(), 8.25);
    }

    #[test]
    fn round_trips_and_quoting() {
        assert_eq!(
            parse_rtt("10.0.0.2 0.412\n10.0.0.3 \n"),
            vec![("10.0.0.2".into(), Some(0.412)), ("10.0.0.3".into(), None)]
        );
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        assert!(rtt_check(&["10.0.0.2:7401".into()]).contains("'10.0.0.2'"));
    }
}
