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
