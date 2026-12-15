//! Linux desktop integration. The session bus carries commands, never credentials or profile data.
use super::desktop::{self, Action, Desktop};
use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use ksni::{TrayMethods, menu::StandardItem};
use std::{env, path::PathBuf, process::Output, sync::Arc};
use tokio::{
    process::Command,
    sync::{Notify, mpsc, watch},
};
use zbus::{Connection, Proxy, fdo::RequestNameFlags, object_server::ResponseDispatchNotifier};

const SERVICE: &str = "io.hpcl.Celliary.Connect";
const OBJECT: &str = "/io/hpcl/Celliary/Connect";
const TITLE: &str = "Celliary Connect";

pub(super) fn graphical() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|v| !v.is_empty()))
}

struct Commands {
    events: mpsc::Sender<Action>,
    stop: Arc<Notify>,
}
#[zbus::interface(name = "io.hpcl.Celliary.Connect")]
impl Commands {
    fn open_panel(&self) {
        let _ = self.events.try_send(Action::Open);
    }
    fn switch_profile(&self) {
        let _ = self.events.try_send(Action::Switch);
    }
    fn disconnect(&self) -> ResponseDispatchNotifier<()> {
        let (reply, sent) = ResponseDispatchNotifier::new(());
        let stop = self.stop.clone();
        tokio::spawn(async move {
            sent.await;
            stop.notify_one();
        });
        reply
    }
}

async fn send(bus: &Connection, method: &str) -> Result<(), String> {
    let proxy = Proxy::new(bus, SERVICE, OBJECT, SERVICE)
        .await
        .map_err(|e| e.to_string())?;
    proxy
        .call::<_, _, ()>(method, &())
        .await
        .map_err(|_| "No Celliary Connect client is running in this desktop session.".into())
}

pub(super) async fn control(disconnect: bool) -> Result<(), String> {
    let bus = Connection::session().await.map_err(|e| e.to_string())?;
    send(
        &bus,
        if disconnect {
            "Disconnect"
        } else {
            "SwitchProfile"
        },
    )
    .await
}

struct Indicator {
    events: mpsc::Sender<Action>,
    visible: watch::Sender<bool>,
    status: String,
}

impl Indicator {
    fn item(label: &str, action: Action) -> ksni::MenuItem<Self> {
        StandardItem {
            label: label.into(),
            activate: Box::new(move |tray: &mut Self| {
                let _ = tray.events.try_send(action);
            }),
            ..Default::default()
        }
        .into()
    }
}

impl ksni::Tray for Indicator {
    fn id(&self) -> String {
        "celliary-connect".into()
    }
    fn title(&self) -> String {
        format!("{TITLE} · {}", self.status)
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: TITLE.into(),
            description: self.status.clone(),
            ..Default::default()
        }
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let pixels: &[u8; 32 * 32 * 4] = include_bytes!("icon.argb");
        vec![ksni::Icon {
            width: 32,
            height: 32,
            data: pixels.to_vec(),
        }]
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.events.try_send(Action::Open);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        vec![
            Self::item("Open panel", Action::Open),
            Self::item("Switch profile…", Action::Switch),
            ksni::MenuItem::Separator,
            Self::item("Disconnect and exit", Action::Exit),
        ]
    }
    fn watcher_online(&self) {
        let _ = self.visible.send(true);
    }
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        let _ = self.visible.send(false);
        true
    }
}

// Some desktops have no StatusNotifier host. Keep the controls usable there,
// and stop any open fallback dialog if the tray returns or the client exits.
async fn dialog(title: &str, zenity: &[&str], kdialog: &[&str]) -> Option<Output> {
    for (tool, args) in [("zenity", zenity), ("kdialog", kdialog)] {
        if let Ok(output) = Command::new(tool)
            .args(["--title", title])
            .args(args)
            .kill_on_drop(true)
            .output()
            .await
        {
            return Some(output);
        }
    }
    None
}

pub(super) async fn alert(error: &str) {
    if dialog(
        TITLE,
        &["--error", "--no-markup", "--text", error],
        &["--error", error],
    )
    .await
    .is_none()
    {
        eprintln!("{error}");
    }
}

async fn pick_file(identity: bool) -> Option<PathBuf> {
    let (title, filter, glob) = if identity {
        (
            "Select this computer's operator SSH private key",
            "All files",
            "*",
        )
    } else {
        (
            "Select a trusted Celliary setup or connection profile",
            "Celliary profiles",
            "*.json",
        )
    };
    if let Ok(request) = SelectedFiles::open_file()
        .title(title)
        .accept_label("Connect")
        .multiple(false)
        .filter(FileFilter::new(filter).glob(glob))
        .send()
        .await
    {
        return request.response().ok()?.uris().first()?.to_file_path().ok();
    }
    let Some(output) = dialog(
        title,
        &[
            "--file-selection",
            &format!("--file-filter={filter} | {glob}"),
        ],
        &["--getopenfilename", ".", glob],
    )
    .await
    else {
        eprintln!(
            "No file chooser found. Use --profile PATH --remember with a local SSH key path."
        );
        return None;
    };
    let name = String::from_utf8(output.stdout).ok()?;
    let file = PathBuf::from(name.trim_end_matches(['\n', '\r']));
    (output.status.success() && file.is_absolute()).then_some(file)
}

async fn fallback(status: &str) -> Action {
    let label = format!("Connected to {status}. Keep this window open while using the panel.");
    let result = dialog(
        TITLE,
        &[
            "--question",
            "--no-markup",
            "--text",
            &label,
            "--ok-label=Open panel",
            "--extra-button=Switch profile",
            "--cancel-label=Disconnect and exit",
        ],
        &[
            "--menu",
            &label,
            "Open",
            "Open panel",
            "Switch",
            "Switch profile",
            "Exit",
            "Disconnect and exit",
        ],
    )
    .await;
    match result {
        Some(out) if out.stdout.starts_with(b"Switch") => Action::Switch,
        Some(out) if out.stdout.starts_with(b"Exit") => Action::Exit,
        Some(out) if out.status.success() => Action::Open,
        Some(_) => Action::Exit,
        None => {
            eprintln!("Use celliary-connect --disconnect or Ctrl+C to close the tunnel.");
            std::future::pending().await
        }
    }
}

struct Linux {
    events: mpsc::Receiver<Action>,
    visible: watch::Receiver<bool>,
    indicator: Option<ksni::Handle<Indicator>>,
    status: String,
}

impl Desktop for Linux {
    async fn choose(&mut self) -> Option<PathBuf> {
        pick_file(false).await
    }
    async fn choose_identity(&mut self) -> Option<PathBuf> {
        pick_file(true).await
    }
    async fn notify(&mut self, error: &str) {
        alert(error).await;
    }
    async fn retry(&mut self, error: &str) -> bool {
        let message = format!("{error}\n\nChoose another trusted connection profile?");
        if let Some(out) = dialog(
            TITLE,
            &["--question", "--no-markup", "--text", &message],
            &["--yesno", &message],
        )
        .await
        {
            out.status.success()
        } else {
            eprintln!("{error}");
            false
        }
    }
    async fn status(&mut self, text: &str) {
        self.status = text.to_owned();
        if let Some(handle) = &self.indicator {
            handle.update(|tray| tray.status = text.to_owned()).await;
        }
    }
    async fn next_action(&mut self) -> Action {
        loop {
            let tray = self.indicator.is_some() && *self.visible.borrow_and_update();
            tokio::select! {
                request=self.events.recv()=>return request.unwrap_or(Action::Exit),
                value=fallback(&self.status),if !tray=>return value,
                result=self.visible.changed(),if self.indicator.is_some()=>{
                    if result.is_err(){self.indicator=None;}
                }
            }
        }
    }
}

async fn register(bus: &Connection, commands: Commands) -> Result<bool, String> {
    bus.object_server()
        .at(OBJECT, commands)
        .await
        .map_err(|e| e.to_string())?;
    // The zbus default would replace the active instance and leave its tunnel running.
    match bus
        .request_name_with_flags(SERVICE, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Err(zbus::Error::NameTaken) => {
            send(bus, "OpenPanel").await?;
            Ok(false)
        }
        Err(e) => Err(e.to_string()),
        Ok(_) => Ok(true),
    }
}

pub(super) async fn run(path: Option<PathBuf>, remember: bool) -> Result<(), String> {
    let bus = Connection::session().await.map_err(|e| {
        format!("No desktop session bus. Use --no-open for a foreground tunnel. {e}")
    })?;
    let (tx, events) = mpsc::channel(8);
    let stop = Arc::new(Notify::new());
    if !register(
        &bus,
        Commands {
            events: tx.clone(),
            stop: stop.clone(),
        },
    )
    .await?
    {
        return Ok(());
    }
    let (visibility, visible) = watch::channel(true);
    let status = "Connecting".to_string();
    let indicator = Indicator {
        events: tx,
        visible: visibility,
        status: status.clone(),
    }
    .spawn()
    .await
    .ok();
    let ui = Linux {
        events,
        visible,
        indicator,
        status,
    };
    tokio::select! {
        _ = desktop::serve(ui, path, remember) => {},
        _ = tokio::signal::ctrl_c() => {},
        _ = stop.notified() => {},
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{process::Stdio, time::Duration};
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        time::timeout,
    };

    #[tokio::test]
    async fn second_launch_reopens_the_original_connection() {
        // Never contact the developer's live desktop or start an SSH session.
        let mut daemon = match Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Ok(child) => child,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => panic!("{e}"),
        };
        timeout(Duration::from_secs(10), async {
            let address = BufReader::new(daemon.stdout.take().unwrap())
                .lines()
                .next_line()
                .await
                .unwrap()
                .unwrap();
            let bus = || {
                zbus::connection::Builder::address(address.as_str())
                    .unwrap()
                    .build()
            };
            let first = bus().await.unwrap();
            let second = bus().await.unwrap();
            let (events, mut rx) = mpsc::channel(4);
            let stop = Arc::new(Notify::new());
            let commands = || Commands {
                events: events.clone(),
                stop: stop.clone(),
            };
            assert!(register(&first, commands()).await.unwrap());
            let (other, _other_rx) = mpsc::channel(1);
            assert!(
                !register(
                    &second,
                    Commands {
                        events: other,
                        stop: Arc::new(Notify::new())
                    }
                )
                .await
                .unwrap()
            );
            assert_eq!(rx.recv().await, Some(Action::Open));
            send(&second, "SwitchProfile").await.unwrap();
            assert_eq!(rx.recv().await, Some(Action::Switch));
            send(&second, "Disconnect").await.unwrap();
            stop.notified().await;
        })
        .await
        .unwrap();
        daemon.kill().await.unwrap();
    }
}
