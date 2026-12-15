mod install;
pub(crate) mod mesh;
mod prepare;
mod tunnel;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::net::TcpListener;

type Result<T> = std::result::Result<T, String>;
type Shared = Arc<Operator>;

struct Operator {
    host: String,
    token: String,
    kit: Option<PathBuf>,
    job: Mutex<Job>,
    tunnel: Mutex<Option<tunnel::Tunnel>>,
    last: Mutex<Instant>,
    stop: tokio::sync::Notify,
}

#[derive(Default)]
struct Job {
    running: bool,
    lines: Vec<String>,
    result: Option<Result<Value>>,
    checked: Option<(String, Instant)>,
    inspected: Option<(String, Instant)>,
    sources: Option<String>,
}

tokio::task_local! { static OPERATOR: Shared; }

pub fn progress(message: impl Into<String>) {
    let message = message.into();
    if OPERATOR
        .try_with(|app| {
            let mut job = app.job.lock();
            if job.lines.len() < 500 {
                job.lines.push(message.clone());
            }
        })
        .is_err()
    {
        println!("{message}");
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    op: String,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    confirm: String,
}

fn fingerprint(input: &Value) -> String {
    super::digest(input.to_string().as_bytes())
}

fn host_id(input: &Value) -> String {
    fingerprint(&json!([input["hosts"], input["identity"]]))
}

impl Job {
    fn begin(&mut self, call: &Call) -> Result<()> {
        if self.running {
            return Err("Another task is already running.".into());
        }
        if call.op == "prepare" {
            let Some((digest, when)) = self.inspected.take() else {
                return Err("Inspect this host first.".into());
            };
            if when.elapsed() > Duration::from_secs(600) || digest != host_id(&call.input) {
                return Err("The host changed or inspection expired. Inspect it again.".into());
            }
        }
        if call.op == "apply" {
            let Some((digest, when)) = self.checked.take() else {
                return Err("Run checks first.".into());
            };
            if when.elapsed() > Duration::from_secs(600)
                || digest != fingerprint(&call.input)
                || call.confirm != "APPLY"
            {
                return Err("Settings changed, confirmation missing or checks expired. Check the plan again.".into());
            }
        }
        *self = Self {
            running: true,
            ..Self::default()
        };
        Ok(())
    }
}

async fn dispatch(app: &Shared, call: Call) -> Result<Value> {
    match call.op.as_str() {
        "check" | "apply" => {
            install::run(app, install::form(call.input)?, call.op == "check").await
        }
        "inspect" | "prepare" => {
            prepare::run(
                install::form(call.input)?,
                call.op == "inspect",
                &call.confirm,
            )
            .await
        }
        "pin" => {
            let address = call.input.as_str().ok_or("Enter an SSH address.")?;
            install::endpoint(address)?;
            Ok(json!({"fingerprint":crate::join::Ssh::fingerprint(address).await?}))
        }
        "panel" => tunnel::open(app, install::form(call.input)?).await,
        "disconnect" => {
            app.tunnel.lock().take();
            Ok(json!({}))
        }
        "profile" => install::profile(std::path::Path::new(
            call.input.as_str().ok_or("Choose a recovery folder.")?,
        )),
        "inventory" => install::load(call.input.as_str().ok_or("Choose the inventory file.")?),
        "browse" => choose(call.input.as_str() == Some("dir")).await,
        _ => Err("Unknown task.".into()),
    }
}

#[cfg(windows)]
async fn choose(folder: bool) -> Result<Value> {
    let path = tokio::task::spawn_blocking(move || {
        let dialog = rfd::FileDialog::new();
        if folder {
            dialog.pick_folder()
        } else {
            dialog.pick_file()
        }
    })
    .await
    .map_err(|_| "The file picker is unavailable.")?;
    Ok(json!({"path":path}))
}

#[cfg(not(windows))]
async fn choose(folder: bool) -> Result<Value> {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = tokio::process::Command::new("osascript");
        c.arg("-e").arg(if folder {
            "POSIX path of (choose folder)"
        } else {
            "POSIX path of (choose file)"
        });
        c
    } else {
        let mut c = tokio::process::Command::new("zenity");
        c.arg("--file-selection");
        if folder {
            c.arg("--directory");
        }
        c
    };
    let result = cmd
        .output()
        .await
        .map_err(|_| "No file picker available. Enter the local path directly.")?;
    Ok(
        json!({"path":result.status.success().then(||String::from_utf8_lossy(&result.stdout).trim().to_string())}),
    )
}

async fn verified_call(call: Call, previous: Option<String>) -> Result<(Call, Option<String>)> {
    if !matches!(call.op.as_str(), "check" | "apply") {
        return Ok((call, None));
    }
    tokio::task::spawn_blocking(move || {
        let hash = install::sources(&call.input)?;
        if call.op == "apply" && previous.as_ref() != Some(&hash) {
            return Err("Files changed. Run checks again.".into());
        }
        Ok((call, Some(hash)))
    })
    .await
    .map_err(|_| "Cannot verify installation files.")?
}

async fn action(State(app): State<Shared>, Json(call): Json<Call>) -> Json<Value> {
    if call.op == "status" {
        let job = app.job.lock();
        return Json(json!({"running":job.running,"lines":job.lines,"result":job.result}));
    }
    if call.op == "defaults" {
        return Json(install::defaults(app.kit.as_deref()));
    }
    let previous = {
        let mut job = app.job.lock();
        let previous = job.sources.clone();
        if let Err(e) = job.begin(&call) {
            return Json(json!({"error":e}));
        }
        previous
    };
    if call.op == "exit" {
        app.stop.notify_one();
        return Json(json!({"ok":true}));
    }
    tokio::spawn(async move {
        let inspected = (call.op == "inspect").then(|| host_id(&call.input));
        let checked = (call.op == "check").then(|| fingerprint(&call.input));
        let ctx = app.clone();
        let task = async move {
            let (call, sources) = verified_call(call, previous).await?;
            let value = dispatch(&ctx, call).await?;
            Ok((value, sources))
        };
        let result = tokio::spawn(OPERATOR.scope(app.clone(), task))
            .await
            .unwrap_or_else(|_| {
                Err("The task stopped unexpectedly. Review host state before retrying.".to_string())
            });
        let mut job = app.job.lock();
        job.result = Some(result.map(|(value, sources)| {
            job.inspected = inspected.map(|hash| (hash, Instant::now()));
            job.sources = sources;
            job.checked = checked.map(|hash| (hash, Instant::now()));
            value
        }));
        job.running = false;
        *app.last.lock() = Instant::now();
    });
    Json(json!({"ok":true}))
}

fn authorized(app: &Operator, req: &Request) -> bool {
    let headers = req.headers();
    if headers.get("host").and_then(|v| v.to_str().ok()) != Some(app.host.as_str()) {
        return false;
    }
    if req.method() == Method::GET {
        return true;
    }
    req.method() == Method::POST
        && headers
            .get("origin")
            .is_some_and(|v| v == format!("http://{}", app.host).as_str())
        && headers
            .get("x-celliary-setup")
            .is_some_and(|v| v == app.token.as_str())
}

async fn guard(State(app): State<Shared>, req: Request, next: Next) -> Response {
    if !authorized(&app, &req) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.method() == Method::POST {
        *app.last.lock() = Instant::now();
    }
    let mut response = next.run(req).await;
    let h = response.headers_mut();
    h.insert("cache-control", HeaderValue::from_static("no-store"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    h.insert("content-security-policy",HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"));
    response
}

fn router(app: Shared) -> Router {
    Router::new()
        .route("/", get(async || Html(include_str!("index.html"))))
        .route(
            "/setup.js",
            get(async || {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("setup.js"),
                )
            }),
        )
        .route(
            "/setup.css",
            get(async || {
                (
                    [("content-type", "text/css; charset=utf-8")],
                    include_str!("setup.css"),
                )
            }),
        )
        .route("/api", post(action))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

fn operator(host: String, kit: Option<PathBuf>) -> Shared {
    Arc::new(Operator {
        host,
        kit,
        token: hex::encode(rand::random::<[u8; 32]>()),
        job: Mutex::default(),
        tunnel: Mutex::default(),
        last: Mutex::new(Instant::now()),
        stop: Default::default(),
    })
}

pub async fn serve(kit: Option<PathBuf>, no_open: bool) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| e.to_string())?;
    let host = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .to_string();
    let app = operator(host, kit);
    let url = format!("http://{}/#{}", app.host, app.token);
    println!(
        "Celliary setup is local to this computer. Keep this window open. Press Ctrl+C to exit."
    );
    if no_open || webbrowser::open(&url).is_err() {
        println!("Private setup URL (do not share) {url}");
    }
    axum::serve(listener,router(app.clone())).with_graceful_shutdown(async move{
        loop{
            tokio::select!{
                _=app.stop.notified()=>break,
                _=tokio::time::sleep(Duration::from_secs(60))=>{
                    if !app.job.lock().running && app.last.lock().elapsed()>Duration::from_secs(1800){break;}
                }
            }
        }
    }).await.map_err(|e|e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(host: &str, origin: &str, token: &str) -> Request {
        Request::builder()
            .method("POST")
            .uri("/api")
            .header("host", host)
            .header("origin", origin)
            .header("x-celliary-setup", token)
            .body(axum::body::Body::empty())
            .unwrap()
    }

    #[test]
    fn local_setup_requires_host_origin_and_capability() {
        let host = "127.0.0.1:30200";
        let origin = "http://127.0.0.1:30200";
        let server = operator(host.into(), None);
        let key = &server.token;
        assert!(authorized(&server, &request(host, origin, key)));
        assert!(!authorized(&server, &request("other.invalid", origin, key)));
        assert!(!authorized(
            &server,
            &request(host, "https://other.invalid", key)
        ));
        assert!(!authorized(&server, &request(host, origin, "invalid")));
        assert!(!authorized(
            &server,
            &request(host, origin, &operator(host.into(), None).token)
        ));
    }

    #[test]
    fn changes_require_recent_single_use_approval() {
        let mut job = Job::default();
        let mut call = Call {
            op: "apply".into(),
            input: json!({"latency":10}),
            confirm: "APPLY".into(),
        };
        assert!(job.begin(&call).is_err());
        job.checked = Some((
            fingerprint(&call.input),
            Instant::now() - Duration::from_secs(610),
        ));
        assert!(job.begin(&call).is_err());
        job.checked = Some((fingerprint(&call.input), Instant::now()));
        call.input["latency"] = 5.into();
        assert!(job.begin(&call).is_err());
        job.checked = Some((fingerprint(&call.input), Instant::now()));
        job.begin(&call).unwrap();
        assert!(job.begin(&call).is_err());
        job.running = false;
        assert!(job.begin(&call).is_err());
        call.op = "prepare".into();
        call.input = json!({"hosts":[{"server":"one"}]});
        assert!(job.begin(&call).is_err());
        job.inspected = Some((host_id(&call.input), Instant::now()));
        call.input["hosts"][0]["server"] = "two".into();
        assert!(job.begin(&call).is_err());
        job.inspected = Some((host_id(&call.input), Instant::now()));
        job.begin(&call).unwrap();
    }

    #[test]
    fn checks_cover_replaced_files_and_nested_panel_assets() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("linux");
        let panel = dir.path().join("dist");
        std::fs::create_dir_all(panel.join("vendor")).unwrap();
        let asset = panel.join("vendor/a.js");
        std::fs::write(&binary, b"old").unwrap();
        std::fs::write(&asset, b"old").unwrap();
        let form = json!({"binary":binary,"panel":panel});
        let a = install::sources(&form).unwrap();
        std::fs::write(&binary, b"new").unwrap();
        let b = install::sources(&form).unwrap();
        assert_ne!(a, b);
        std::fs::write(&asset, b"new").unwrap();
        assert_ne!(b, install::sources(&form).unwrap());
    }

    #[test]
    fn inventory_import_omits_password_material() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("inventory.toml");
        let private = d.path().join("initial.pass");
        std::fs::write(&private, "synthetic value").unwrap();
        std::fs::write(&file,format!("[[host]]\nserver='alpha'\naddress='192.0.2.2'\nhost_key='SHA256:test'\npassword_file='{}'",private.display())).unwrap();
        let view = install::load(file.to_str().unwrap()).unwrap();
        assert_eq!(view["hosts"][0]["method"], "file");
        assert!(!view.to_string().contains("synthetic value"));
        std::fs::write(&file, "password='synthetic value'").unwrap();
        assert!(
            !install::load(file.to_str().unwrap())
                .unwrap_err()
                .contains("synthetic value")
        );
    }
}
