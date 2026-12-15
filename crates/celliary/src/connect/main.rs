#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, target_os = "linux"))]
mod desktop;
#[cfg(target_os = "linux")]
mod linux;
mod profile;
#[cfg(windows)]
mod tray;

use celliary::{
    panel::Tunnel,
    ssh::{self, Auth, Ssh},
};
use clap::Parser;
use profile::Profile;
use std::{path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(
    name = "celliary-connect",
    version,
    about = "Open the private panel over a verified SSH connection"
)]
struct Options {
    /// Import a trusted setup.json, setup-profile.json or connect.json.
    #[arg(long)]
    profile: Option<PathBuf>,
    /// Save only connection settings for future launches after verification.
    #[arg(long, requires = "profile")]
    remember: bool,
    /// Verify connectivity, then exit without opening a browser.
    #[arg(long, conflicts_with = "no_open")]
    check: bool,
    /// Print the loopback address and keep the tunnel open without starting a browser.
    #[arg(long)]
    no_open: bool,
    /// Close this user's running desktop connection.
    #[cfg(target_os = "linux")]
    #[arg(long, exclusive = true)]
    disconnect: bool,
    /// Ask the running desktop client to select a new profile.
    #[cfg(target_os = "linux")]
    #[arg(long, exclusive = true)]
    switch_profile: bool,
}

struct Connected {
    tunnel: Tunnel,
    server: String,
}

async fn connect(profile: &Profile, remember: bool) -> Result<Connected, String> {
    let key = ssh::identity(&profile.identity)?;
    let mut failures = Vec::new();
    for h in &profile.hosts {
        let attempt = async {
            // A panel connection needs only direct TCP forwarding, never a root shell.
            let ssh = Ssh::connect(
                &h.address,
                "celliary-admin",
                Auth::Key(key.clone()),
                Some(h.pin.clone()),
            )
            .await?;
            Tunnel::start(ssh, &h.server, profile.cell.as_deref()).await
        };
        match tokio::time::timeout(Duration::from_secs(12), attempt).await {
            Ok(Ok(tunnel)) => {
                if remember {
                    profile.remember()?;
                }
                return Ok(Connected {
                    tunnel,
                    server: h.server.clone(),
                });
            }
            Ok(Err(e)) => failures.push(format!("{} · {e}", h.server)),
            Err(_) => failures.push(format!("{} · Timed out", h.server)),
        }
    }
    Err(format!(
        "No verified panel was reachable.\n\n{}",
        failures.join("\n")
    ))
}

fn show(connected: &Connected) -> Result<(), String> {
    let url = connected.tunnel.url();
    webbrowser::open(&url).map_err(|_| format!("Open this address in your browser\n{url}"))
}

async fn run(options: Options) -> Result<(), String> {
    let profile = options.profile.or_else(profile::default_profile);
    #[cfg(target_os = "linux")]
    {
        if options.disconnect || options.switch_profile {
            return linux::control(options.disconnect).await;
        }
        if !options.check && !options.no_open && linux::graphical() {
            return linux::run(profile, options.remember).await;
        }
    }
    #[cfg(windows)]
    if !options.check && !options.no_open {
        return tray::run(profile, options.remember).await;
    }
    let path = profile.ok_or("Select a configuration with --profile PATH --remember.")?;
    let panel = connect(&Profile::load(&path)?, options.remember).await?;
    println!("{} {}", panel.server, panel.tunnel.url());
    if options.check {
        return Ok(());
    }
    if !options.no_open {
        show(&panel)?;
    }
    tokio::signal::ctrl_c().await.map_err(|e| e.to_string())
}

#[tokio::main(worker_threads = 2)]
async fn main() {
    let options = Options::parse();
    #[cfg(windows)]
    let desktop = !options.check && !options.no_open;
    #[cfg(target_os = "linux")]
    let desktop = linux::graphical()
        && !options.check
        && !options.no_open
        && !options.disconnect
        && !options.switch_profile;
    if let Err(error) = run(options).await {
        #[cfg(target_os = "linux")]
        if desktop {
            linux::alert(&error).await;
        }
        #[cfg(windows)]
        if desktop {
            tray::alert(&error);
        }
        eprintln!("{error}");
        std::process::exit(1);
    }
}
