//! SSH transport shared by the installer and the standalone panel client.
use russh::ChannelMsg;
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg};
use std::path::Path;
use std::time::Duration;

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
