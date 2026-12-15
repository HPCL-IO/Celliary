use super::{
    Result, Shared,
    install::{Form, endpoint, path},
    progress,
};
use crate::{access, client::Api, join};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
};

pub(super) struct Tunnel {
    task: JoinHandle<()>,
    port: u16,
}
impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) async fn open(app: &Shared, mut f: Form) -> Result<Value> {
    if f.hosts.len() != 1 {
        return Err("Choose one voter.".into());
    }
    let h = f.hosts.pop().unwrap().host()?;
    endpoint(&h.address)?;
    let file = path(&f.identity)
        .unwrap_or_else(|| std::path::Path::new(&f.output).join("operator_ed25519"));
    let key = join::identity(&file)?;
    progress(format!("Verifying SSH access to {}", h.server));
    let ssh = Arc::new(access::verify(&h.address, &h.host_key, &key).await?);
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let task = tokio::spawn(async move {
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
    let tunnel = Tunnel { task, port };
    let api = Api::local(port, None)?;
    let response = api
        .get("/api/v1/health")
        .await
        .map_err(|_| "No panel response. Choose a voter with a running panel.")?;
    if response.is_null() {
        return Err("No panel health report.".into());
    }
    *app.tunnel.lock() = Some(tunnel);
    Ok(json!({"url":api.base,"message":"Private panel connected. Leave setup running."}))
}

pub(super) async fn sign_in(app: &Shared, f: &Form) -> Result<Api> {
    let port = app
        .tunnel
        .lock()
        .as_ref()
        .filter(|t| !t.task.is_finished())
        .map(|t| t.port)
        .ok_or("Connect a voter in the Panel tab first.")?;
    let text = std::fs::read_to_string(&f.owner_file).map_err(|_| "Choose your owner key file.")?;
    let key = crate::KeyFile::from_json(&text)
        .map_err(|_| "Invalid owner key file.")?
        .unlock(Some(&f.owner))
        .map_err(|_| "Could not unlock this key.")?;
    let api = Api::local(port, None)?;
    let response = api.key_login(&f.admin, &key).await?;
    let token = response["token"].as_str().ok_or("Panel sign-in failed.")?;
    Api::local(port, Some(token.to_owned()))
}
