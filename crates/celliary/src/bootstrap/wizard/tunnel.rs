use super::{
    Result, Shared,
    install::{Form, endpoint, path},
    progress,
};
use crate::{access, client::Api, join};
pub(super) use celliary::panel::Tunnel;
use serde_json::{Value, json};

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
    let ssh = access::verify(&h.address, &h.host_key, &key).await?;
    let tunnel = Tunnel::start(ssh, &h.server, None).await?;
    let url = tunnel.url();
    *app.tunnel.lock() = Some(tunnel);
    Ok(json!({"url":url,"message":"Private panel connected. Leave setup running."}))
}

pub(super) async fn sign_in(app: &Shared, f: &Form) -> Result<Api> {
    let port = app
        .tunnel
        .lock()
        .as_ref()
        .filter(|t| t.running())
        .map(|t| t.port())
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
