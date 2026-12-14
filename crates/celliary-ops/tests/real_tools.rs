mod support;

use celliary_core::*;
use celliary_ops::AlertsConfig;
use celliary_ops::ansible::{Recap, parse_recap, write_bundle};
use celliary_ops::message::Message;
use celliary_ops::sink::{RealSink, Secret, Sink};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

struct Gone(Vec<String>);

impl Drop for Gone {
    fn drop(&mut self) {
        for name in &self.0 {
            let _ = Command::new("podman")
                .args(["rm", "-f", "-t", "1", name])
                .output();
        }
    }
}

fn podman(args: &[&str]) -> (i32, String) {
    let out = Command::new("podman")
        .args(args)
        .output()
        .expect("podman runs");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), text)
}

fn must(args: &[&str]) -> String {
    let (code, text) = podman(args);
    assert_eq!(code, 0, "podman {args:?}: {text}");
    text
}

fn exec(name: &str, script: &str) -> (i32, String) {
    podman(&["exec", name, "sh", "-c", script])
}

fn test_value() -> String {
    celliary_core::crypto::KeyPair::generate()
        .public_b64()
        .replace(['-', '_', '='], "")
}

struct Pki {
    ca: String,
    cert: String,
    key: String,
}

fn pki() -> Pki {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(DnType::CommonName, "celliary-ops test CA");
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    let cert = leaf
        .signed_by(&key, &Issuer::from_params(&ca, &ca_key))
        .unwrap();
    Pki {
        ca: ca_cert.pem(),
        cert: cert.pem(),
        key: key.serialize_pem(),
    }
}

fn mailpit(name: &str, smtp: u16, ui: u16, mode: &str, dir: &Path) {
    let _ = podman(&["rm", "-f", name]);
    must(&[
        "create",
        "--name",
        name,
        "-p",
        &format!("127.0.0.1:{smtp}:1025"),
        "-p",
        &format!("127.0.0.1:{ui}:8025"),
        "docker.io/axllent/mailpit:latest",
        "--smtp-tls-cert",
        "/certs/cert.pem",
        "--smtp-tls-key",
        "/certs/key.pem",
        mode,
        "--smtp-auth-accept-any",
    ]);
    must(&[
        "cp",
        &format!("{}/.", dir.display()),
        &format!("{name}:/certs"),
    ]);
    must(&["start", name]);
}

async fn wait_http(url: &str) {
    for _ in 0..100 {
        if reqwest::get(url)
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("{url} did not come up");
}

fn email_message() -> Message {
    let f = support::Mesh::fixture(&["ams"]);
    let state = f.state();
    let alert = Alert {
        id: ObjectId::new("a1").unwrap(),
        cell: Some(CellId::new("ams").unwrap()),
        severity: Severity::Critical,
        key: "ams/disk".into(),
        text: "disk 93% full".into(),
        raised: Hlc::new(f.clock_ms, 0),
        resolved: None,
        server: None,
        acked: None,
        deliveries: Vec::new(),
    };
    Message::alert(&state, &alert, f.clock_ms)
}

#[tokio::test]
#[ignore = "needs Podman: cargo test -p celliary-ops --test real_tools -- --ignored --test-threads=1"]
async fn email_goes_out_over_starttls_and_implicit_tls() {
    let dir = tempfile::tempdir().unwrap();
    let p = pki();
    std::fs::write(dir.path().join("cert.pem"), &p.cert).unwrap();
    std::fs::write(dir.path().join("key.pem"), &p.key).unwrap();
    let _gone = Gone(vec![
        "celliary-ops-smtp-starttls".into(),
        "celliary-ops-smtp-tls".into(),
    ]);
    mailpit(
        "celliary-ops-smtp-starttls",
        22025,
        22080,
        "--smtp-require-starttls",
        dir.path(),
    );
    mailpit(
        "celliary-ops-smtp-tls",
        22465,
        22081,
        "--smtp-require-tls",
        dir.path(),
    );
    let sink = RealSink::new(AlertsConfig::default()).unwrap();
    let msg = email_message();
    let ch = AlertChannel {
        id: ObjectId::new("mail").unwrap(),
        kind: ChannelKind::Email,
        name: "mail".into(),
        target: "ops@example.net, oncall@example.net".into(),
        secret_ref: None,
        min_severity: Severity::Warning,
        enabled: true,
    };
    let password = test_value();
    for (port, ui, tls) in [(22025, 22080, "starttls"), (22465, 22081, "tls")] {
        wait_http(&format!("http://127.0.0.1:{ui}/api/v1/messages")).await;
        let secret = Secret::from([
            ("host".into(), "localhost".into()),
            ("port".into(), port.to_string()),
            ("from".into(), "Celliary <celliary@example.net>".into()),
            ("username".into(), "celliary".into()),
            ("password".into(), password.clone()),
            ("tls".into(), tls.into()),
            ("ca_pem".into(), p.ca.clone()),
        ]);
        let r = sink.send(&ch, &secret, None, &msg).await;
        assert!(
            r.as_ref().is_ok_and(|d| d.starts_with("SMTP")),
            "{tls}: {r:?}"
        );
        let list: serde_json::Value =
            reqwest::get(format!("http://127.0.0.1:{ui}/api/v1/messages"))
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        assert_eq!(list["total"], 1, "{list}");
        let m = &list["messages"][0];
        assert_eq!(m["Subject"], msg.subject);
        assert_eq!(m["To"].as_array().unwrap().len(), 2);
        let full: serde_json::Value = reqwest::get(format!(
            "http://127.0.0.1:{ui}/api/v1/message/{}",
            m["ID"].as_str().unwrap()
        ))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        assert!(full["Text"].as_str().unwrap().contains("disk 93% full"));

        let mut untrusted = secret.clone();
        untrusted.remove("ca_pem");
        let e = sink.send(&ch, &untrusted, None, &msg).await.unwrap_err();
        assert!(!e.contains(&password), "{e}");
        assert!(
            e.to_lowercase().contains("certificate") || e.to_lowercase().contains("tls"),
            "{tls}: {e}"
        );
    }
}

fn recap(out: &str) -> Recap {
    parse_recap(out).unwrap_or_else(|| panic!("no PLAY RECAP in:\n{out}"))
}

fn bundle(dir: &Path) {
    let mut vars = celliary_ops::ansible_vars(&celliary_ops::Config::default());
    vars.insert("celliary_data_dir".into(), "/var/lib/celliary".into());
    write_bundle(dir, &vars).unwrap();
}

const PLAY: &str = "cd /opt/celliary-ansible && ANSIBLE_NOCOLOR=1 ANSIBLE_LOCALHOST_WARNING=0 ANSIBLE_PYTHON_INTERPRETER=auto_silent ansible-playbook -c local -i localhost, -e @celliary-vars.json site.yml";

fn apply_twice(name: &str) -> (Recap, Recap) {
    let (code, first) = exec(name, PLAY);
    let a = recap(&first);
    assert_eq!(code, 0, "{first}");
    let (code, second) = exec(name, PLAY);
    let b = recap(&second);
    assert_eq!(code, 0, "{second}");
    (a, b)
}

#[test]
#[ignore = "needs Podman: cargo test -p celliary-ops --test real_tools -- --ignored --test-threads=1"]
fn the_base_system_applies_on_debian_13_and_ubuntu_24_04() {
    let dir = tempfile::tempdir().unwrap();
    bundle(dir.path());
    for (image, name) in [
        (
            "docker.io/library/debian:trixie",
            "celliary-ops-ansible-debian",
        ),
        (
            "docker.io/library/ubuntu:24.04",
            "celliary-ops-ansible-ubuntu",
        ),
    ] {
        let _gone = Gone(vec![name.into()]);
        let _ = podman(&["rm", "-f", name]);
        must(&["run", "-d", "--name", name, image, "sleep", "infinity"]);
        must(&[
            "cp",
            &format!("{}/.", dir.path().display()),
            &format!("{name}:/opt/celliary-ansible"),
        ]);
        let (code, out) = exec(
            name,
            "apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends ansible-core openssh-server >/dev/null",
        );
        assert_eq!(code, 0, "{out}");
        let (first, second) = apply_twice(name);
        assert_eq!((first.failed, first.unreachable), (0, 0), "{image}");
        assert!(first.changed > 0, "{image}");
        assert_eq!(second.changed, 0, "{image}: the second run changed things");
        assert_eq!(second.failed, 0, "{image}");
        let (_, files) = exec(
            name,
            "cat /etc/ssh/sshd_config.d/00-00-celliary.conf /etc/apt/apt.conf.d/52celliary-unattended-upgrades /etc/systemd/journald.conf.d/90-celliary.conf; dpkg -l podman nftables chrony wireguard-tools unattended-upgrades | grep -c '^ii'; sshd -T 2>/dev/null | grep -i '^passwordauthentication'",
        );
        assert!(files.contains("PasswordAuthentication no"), "{files}");
        assert!(files.contains("Automatic-Reboot \"false\""), "{files}");
        assert!(files.contains("SystemMaxUse=2G"), "{files}");
        assert!(
            files.contains("\n5\n"),
            "{image}: packages missing: {files}"
        );
        assert!(files.contains("passwordauthentication no"), "{files}");
    }
}

#[test]
#[ignore = "needs Podman: cargo test -p celliary-ops --test real_tools -- --ignored --test-threads=1"]
fn systemd_restores_the_previous_binary_only_after_a_failed_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let image = "localhost/celliary-ops-systemd:trixie";
    let ctx = dir.path().join("image");
    std::fs::create_dir_all(&ctx).unwrap();
    std::fs::write(
        ctx.join("Containerfile"),
        "FROM docker.io/library/debian:trixie\nRUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends systemd systemd-sysv dbus ansible-core openssh-server python3 && apt-get clean\nSTOPSIGNAL SIGRTMIN+3\nCMD [\"/sbin/init\"]\n",
    )
    .unwrap();
    must(&["build", "-t", image, &ctx.display().to_string()]);
    let bundle_dir = dir.path().join("bundle");
    bundle(&bundle_dir);
    let name = "celliary-ops-ansible-systemd";
    let _gone = Gone(vec![name.into()]);
    let _ = podman(&["rm", "-f", name]);
    must(&["run", "-d", "--name", name, "--systemd=always", image]);
    for _ in 0..60 {
        let (_, s) = exec(name, "systemctl is-system-running");
        if s.trim() == "running" || s.trim() == "degraded" {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    must(&[
        "cp",
        &format!("{}/.", bundle_dir.display()),
        &format!("{name}:/opt/celliary-ansible"),
    ]);
    let (first, second) = apply_twice(name);
    assert_eq!((first.failed, first.unreachable), (0, 0));
    assert_eq!(second.changed, 0);
    let (_, active) = exec(
        name,
        "systemctl is-active unattended-upgrades ssh; systemctl is-enabled apt-daily-upgrade.timer",
    );
    assert_eq!(
        active.split_whitespace().collect::<Vec<_>>(),
        ["active", "active", "enabled"]
    );

    let setup = r#"
printf '#!/bin/sh\necho broken >&2\nexit 1\n' > /usr/local/bin/celliary && chmod 755 /usr/local/bin/celliary
printf '#!/bin/sh\necho previous\nexec sleep infinity\n' > /usr/local/bin/celliary.previous && chmod 755 /usr/local/bin/celliary.previous
printf '[Unit]\nDescription=Celliary agent\n[Service]\nExecStart=/usr/local/bin/celliary agent --config /etc/celliary/agent.toml\nRestart=always\nRestartSec=2\n' > /etc/systemd/system/celliary-agent.service
systemctl daemon-reload
"#;
    let (code, out) = exec(name, setup);
    assert_eq!(code, 0, "{out}");
    let (_, out) = exec(
        name,
        "systemctl start celliary-agent.service; sleep 9; systemctl stop celliary-agent.service; sed -n 2p /usr/local/bin/celliary",
    );
    assert_eq!(
        out.trim(),
        "echo broken >&2",
        "rolled back outside an upgrade"
    );
    let (_, out) = exec(
        name,
        "systemctl reset-failed celliary-agent.service 2>/dev/null; rm -f /run/celliary-rollback.count; mkdir -p /var/lib/celliary/upgrade && echo '{}' > /var/lib/celliary/upgrade/pending.json; systemctl start celliary-agent.service; sleep 14; systemctl is-active celliary-agent.service; sed -n 2p /usr/local/bin/celliary; journalctl -t celliary-rollback --no-pager | grep -c 'restored the previous'",
    );
    let lines: Vec<&str> = out.lines().map(str::trim).collect();
    assert_eq!(lines, ["active", "echo previous", "1"], "{out}");
}
