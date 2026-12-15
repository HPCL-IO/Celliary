use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Session {
    pub api: String,
    pub admin: String,
    pub token: String,
    pub expires_ms: u64,
}

pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("CELLIARY_HOME") {
        return PathBuf::from(dir);
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".config").join("celliary")
}

fn session_path() -> PathBuf {
    config_dir().join("session.json")
}

pub fn save_session(s: &Session) -> Result<(), String> {
    let path = session_path();
    std::fs::create_dir_all(path.parent().expect("session file has a folder"))
        .map_err(|e| e.to_string())?;
    std::fs::write(
        &path,
        serde_json::to_string_pretty(s).expect("session serializes"),
    )
    .map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn load_session() -> Result<Session, String> {
    let text = std::fs::read_to_string(session_path())
        .map_err(|_| "not signed in; run celliary login first".to_string())?;
    serde_json::from_str(&text).map_err(|e| format!("the saved session is damaged: {e}"))
}

pub fn forget_session() {
    let _ = std::fs::remove_file(session_path());
}

pub struct Api {
    pub base: String,
    pub token: Option<String>,
    http: reqwest::Client,
}

impl Api {
    pub fn new(base: &str, token: Option<String>) -> Self {
        let base = base.trim_end_matches('/').to_string();
        let base = if base.starts_with("http://") || base.starts_with("https://") {
            base
        } else {
            format!("http://{base}")
        };
        Self {
            base,
            token,
            http: reqwest::Client::new(),
        }
    }

    pub fn local(port: u16, token: Option<String>) -> Result<Self, String> {
        Ok(Self {
            base: format!("http://127.0.0.1:{port}"),
            token,
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .map_err(|e| e.to_string())?,
        })
    }

    pub async fn key_login(&self, admin: &str, key: &crate::KeyPair) -> Result<Value, String> {
        let data = self
            .post("/api/v1/login/challenge", &json!({"admin":admin}))
            .await?;
        let challenge = login_challenge(admin, &data)?;
        self.post(
            "/api/v1/login/key",
            &json!({"admin":admin,"nonce":challenge.nonce,"signature":challenge.sign(key)}),
        )
        .await
    }

    pub fn from_session() -> Result<Self, String> {
        let s = load_session()?;
        Ok(Self::new(&s.api, Some(s.token)))
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value, String> {
        let req = match &self.token {
            Some(t) => req.bearer_auth(t),
            None => req,
        };
        let resp = req
            .send()
            .await
            .map_err(|e| format!("cannot reach the panel API: {e}"))?;
        let status = resp.status();
        let body: Value = resp.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            Ok(body)
        } else {
            let message = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            let code = body.get("error").and_then(Value::as_str).unwrap_or("");
            Err(format!(
                "{} {code}: {message}{}",
                status.as_u16(),
                body.get("details")
                    .map(|d| format!(" {d}"))
                    .unwrap_or_default()
            ))
        }
    }

    pub async fn get(&self, path: &str) -> Result<Value, String> {
        self.send(self.http.get(format!("{}{path}", self.base)))
            .await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.send(self.http.post(format!("{}{path}", self.base)).json(body))
            .await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Result<Value, String> {
        self.send(self.http.put(format!("{}{path}", self.base)).json(body))
            .await
    }

    pub async fn preview(&self, action: &Value, split_confirmed: bool) -> Result<Value, String> {
        self.post(
            "/api/v1/actions/preview",
            &json!({ "action": action, "split_confirmed": split_confirmed }),
        )
        .await
    }

    pub async fn act(
        &self,
        action: &Value,
        split_confirmed: bool,
        root_sigs: Vec<String>,
    ) -> Result<Value, String> {
        self.post("/api/v1/actions", &json!({ "action": action, "split_confirmed": split_confirmed, "root_sigs": root_sigs })).await
    }
}

fn login_challenge(admin: &str, data: &Value) -> Result<celliary_trust::Challenge, String> {
    let invalid = "Invalid login challenge.";
    let nonce = data["nonce"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains(['\n', '\r']))
        .ok_or(invalid)?;
    let challenge = celliary_trust::Challenge {
        admin: admin.parse().map_err(|_| invalid)?,
        nonce: nonce.into(),
        expires: data["expires_ms"].as_u64().ok_or(invalid)? / 1000,
    };
    if data["message"].as_str().map(str::as_bytes) != Some(challenge.message().as_slice()) {
        return Err(invalid.into());
    }
    Ok(challenge)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn login_signatures_are_bound_to_the_admin_nonce_and_operation() {
        let mut c = json!({"message":"celliary-login-v1\nowner\nabc\n123","nonce":"abc","expires_ms":123000});
        assert!(login_challenge("owner", &c).is_ok());
        assert!(login_challenge("other", &c).is_err());
        c["nonce"] = "xyz".into();
        assert!(login_challenge("owner", &c).is_err());
        c["message"] = "celliary-root-v1\nowner\nxyz\n123".into();
        assert!(login_challenge("owner", &c).is_err());
    }
}
