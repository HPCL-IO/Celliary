use crate::join::{Auth, Ssh, SshPolicy};
use russh::keys::PrivateKey;
use std::sync::Arc;

pub const ADMIN: &str = "celliary-admin";
const INSTALL_ADMIN: &str = r#"set -eu
umask 077
if ! command -v sudo >/dev/null; then
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get -y --no-install-recommends install sudo >/dev/null
fi
if id celliary-admin >/dev/null 2>&1; then
    test -f /etc/celliary/admin-created || { echo 'existing admin is not managed by this installer' >&2; exit 1; }
else
    install -d -m 755 /etc/celliary
    useradd -m -s /bin/bash celliary-admin
    touch /etc/celliary/admin-created
fi
runuser -u celliary-admin -- bash -ec '
    umask 077
    cd "$HOME"
    mkdir -p .ssh
    read -r key
    touch .ssh/authorized_keys
    grep -Fqx -- "$key" .ssh/authorized_keys || printf "\n%s\n" "$key" >> .ssh/authorized_keys
    chmod 700 .ssh
    chmod 600 .ssh/authorized_keys
'
tmp=$(mktemp /etc/sudoers.d/.celliary.XXXXXX)
trap 'rm -f "$tmp"' EXIT
echo 'celliary-admin ALL=(ALL) NOPASSWD:ALL' > "$tmp"
chmod 440 "$tmp"
visudo -cf "$tmp" >/dev/null
mv -fT "$tmp" /etc/sudoers.d/celliary-admin
"#;

const HARDEN: &str = r#"set -eu
umask 077
install -d -m 755 /run/sshd /etc/ssh/sshd_config.d
file=/etc/ssh/sshd_config.d/00-00-celliary.conf
work=$(mktemp -d /run/celliary-ssh.XXXXXX)
if test -e "$file"; then cp -p "$file" "$work/original"; fi
cat > "$work/restore" <<'EOF'
set -eu
file=/etc/ssh/sshd_config.d/00-00-celliary.conf
dir=$(dirname "$0")
if test -e "$dir/original"; then cp -p "$dir/original" "$file"; else rm -f "$file"; fi
/usr/sbin/sshd -t
systemctl reload ssh.service
EOF
systemd-run --quiet --unit=celliary-ssh-restore --on-active=120s /bin/bash "$work/restore"
trap 'systemctl stop celliary-ssh-restore.timer; /bin/bash "$work/restore"' ERR
cat > "$work/keys" <<'EOF'
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
PubkeyAuthentication yes
EOF
install -m 644 "$work/keys" "$file"
/usr/sbin/sshd -t
/usr/sbin/sshd -T > "$work/effective"
for line in 'passwordauthentication no' 'kbdinteractiveauthentication no' 'permitrootlogin no' 'pubkeyauthentication yes'; do
    grep -Fxq "$line" "$work/effective"
done
systemctl reload ssh.service
"#;

pub async fn verify(address: &str, pin: &str, key: &Arc<PrivateKey>) -> Result<Ssh, String> {
    let admin = Ssh::connect(address, ADMIN, Auth::Key(key.clone()), Some(pin.to_owned())).await?;
    admin.must("test \"$(id -u)\" = 0", None).await?;
    Ok(admin)
}

pub async fn prepare(
    ssh: &Ssh,
    address: &str,
    key: &Arc<PrivateKey>,
    policy: SshPolicy,
) -> Result<(), String> {
    let pin = &ssh.fingerprint;
    if verify(address, pin, key).await.is_err() {
        let public = key.public_key().to_openssh().map_err(|e| e.to_string())?;
        ssh.must(INSTALL_ADMIN, Some(format!("{public}\n").as_bytes()))
            .await?;
        verify(address, pin, key).await?;
    }
    if policy == SshPolicy::KeysOnly {
        let current = ssh.must("/usr/sbin/sshd -T", None).await?;
        if ![
            "permitrootlogin no",
            "passwordauthentication no",
            "kbdinteractiveauthentication no",
        ]
        .iter()
        .all(|v| current.lines().any(|l| l == *v))
        {
            ssh.must(HARDEN, None).await?;
            let admin = verify(address, pin, key)
                .await
                .map_err(|e| format!("admin verification failed, SSH rollback pending: {e}"))?;
            admin.must("systemctl is-active --quiet celliary-ssh-restore.timer && systemctl stop celliary-ssh-restore.timer",None).await?;
        }
    }
    println!("verified {ADMIN} with sudo on {address}, SSH policy {policy:?}");
    Ok(())
}

pub fn configure(cfg: &mut celliary_agent::config::AgentConfig, policy: SshPolicy) {
    if policy == SshPolicy::Preserve {
        cfg.ops
            .ansible
            .vars
            .insert("celliary_manage_ssh".into(), "false".into());
        cfg.apply_firewall = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_skips_both_ssh_and_firewall_changes() {
        let mut cfg = celliary_agent::config::AgentConfig::defaults();
        cfg.apply_firewall = true;
        configure(&mut cfg, SshPolicy::Preserve);
        assert!(!cfg.apply_firewall);
        assert_eq!(cfg.ops.ansible.vars["celliary_manage_ssh"], "false");
    }
}
