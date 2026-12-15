//! A private panel listener. The destination is fixed in Ssh::forward_panel.
use crate::ssh::Ssh;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};

pub struct Tunnel {
    task: JoinHandle<()>,
    port: u16,
    server: String,
    cell: Option<String>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        // Dropping the listener task also drops its JoinSet and all forwarded connections.
        self.task.abort();
    }
}

impl Tunnel {
    pub fn port(&self) -> u16 {
        self.port
    }
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    pub fn running(&self) -> bool {
        !self.task.is_finished()
    }

    pub async fn start(ssh: Ssh, server: &str, cell: Option<&str>) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let task = tokio::spawn(async move {
            let ssh = Arc::new(ssh);
            let mut active = JoinSet::new();
            loop {
                tokio::select! {
                    connection=listener.accept()=>{
                        let Ok((mut stream,_))=connection else{break;};
                        if active.len()<48{
                            let session=ssh.clone();
                            active.spawn(async move{let _=session.forward_panel(&mut stream).await;});
                        }
                    }
                    _=active.join_next(),if !active.is_empty()=>{}
                }
            }
        });
        let tunnel = Self {
            task,
            port,
            server: server.to_owned(),
            cell: cell.map(String::from),
        };
        tunnel.verify().await?;
        Ok(tunnel)
    }

    pub async fn verify(&self) -> Result<(), String> {
        if !self.running() {
            return Err("The panel tunnel is closed.".into());
        }
        let report = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|e| e.to_string())?
            .get(format!("{}/api/v1/health", self.url()))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| "Panel unavailable. Choose a voter with a running panel.")?
            .json::<Value>()
            .await
            .map_err(|_| "Invalid panel health report.")?;
        if !matches_panel(&report, &self.server, self.cell.as_deref()) {
            return Err("The panel does not match the selected server and cell.".into());
        }
        Ok(())
    }
}

fn matches_panel(report: &Value, server: &str, cell: Option<&str>) -> bool {
    report["server"] == server && cell.is_none_or(|id| report["cell"] == id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn panel_identity_must_match_the_requested_voter() {
        let report = json!({"server":"one","cell":"west"});
        assert!(matches_panel(&report, "one", Some("west")));
        assert!(matches_panel(&report, "one", None));
        assert!(!matches_panel(&report, "one", Some("east")));
        assert!(!matches_panel(&report, "two", None));
        assert!(!matches_panel(&Value::Null, "one", None));
    }
}
