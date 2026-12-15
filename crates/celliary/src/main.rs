mod access;
mod bootstrap;
mod client;
mod demo;
mod genesis;
mod join;
mod upgrade;

use celliary_agent::config::AgentConfig;
use celliary_agent::runtime::{Extras, write_key};
use celliary_core::crypto::KeyPair;
use celliary_core::*;
use celliary_trust::{KeyFile, Totp, TotpSecret, hash_password, seal_totp};
use clap::{Parser, Subcommand};
use client::{Api, Session};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "celliary",
    version,
    about = "Run applications on plain servers in cells across the planet"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Install the first agents on a private network or a new WireGuard mesh")]
    Bootstrap(bootstrap::Args),
    #[command(about = "Create a node key or an admin key file")]
    Keygen {
        #[arg(long)]
        out: PathBuf,
        #[arg(long, help = "Make an admin key file, sealed with a password")]
        admin: bool,
        #[arg(
            long,
            help = "Read the key file password from this file instead of asking"
        )]
        password_file: Option<PathBuf>,
        #[arg(long, help = "Leave the admin key file without a password")]
        no_password: bool,
    },
    #[command(about = "Create a comb: sign its first journal entries with the root key")]
    Init {
        #[arg(long, help = "Comb plan in TOML: cells, sites, first servers")]
        plan: PathBuf,
        #[arg(long, help = "Root key file; created when missing")]
        root_key: PathBuf,
        #[arg(long)]
        root_password_file: Option<PathBuf>,
        #[arg(
            long,
            help = "The owner's admin key file, used when the plan names no owner_public_key; created when missing"
        )]
        owner_key: Option<PathBuf>,
        #[arg(long)]
        owner_password_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Folder for genesis.json and the keys of servers without one"
        )]
        out: PathBuf,
    },
    #[command(about = "Run the agent of this server, and the panel on voters")]
    Agent {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, help = "genesis.json to load on the first start")]
        seed: Option<PathBuf>,
    },
    #[command(about = "Run a demo comb on this machine, with the panel")]
    Demo {
        #[arg(long, default_value_t = 3)]
        cells: usize,
        #[arg(long, default_value_t = 7400)]
        panel_port: u16,
        #[arg(long, default_value_t = 17400)]
        agent_port: u16,
        #[arg(long, help = "Folder with the built panel UI")]
        ui: Option<PathBuf>,
        #[arg(long)]
        data: Option<PathBuf>,
        #[arg(long, help = "GreptimeDB address for metrics, logs and traces")]
        greptime: Option<String>,
    },
    #[command(about = "Sign in to a panel API")]
    Login {
        #[arg(long)]
        api: String,
        #[arg(long)]
        admin: String,
        #[arg(long, help = "Sign in with an admin key file instead of a password")]
        key_file: Option<PathBuf>,
        #[arg(long)]
        password_file: Option<PathBuf>,
        #[arg(long)]
        otp: Option<String>,
    },
    #[command(about = "Sign out")]
    Logout,
    #[command(about = "Cells, alerts and the split banner")]
    Status,
    #[command(about = "Show the connected cell's network status as JSON")]
    Network,
    #[command(about = "The audit log")]
    Journal {
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        kind: Option<String>,
    },
    #[command(about = "Perform any action from a JSON file (or - for standard input)")]
    Act {
        file: PathBuf,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        split_confirmed: bool,
        #[arg(long, help = "Root key file, for actions that need the root")]
        root_key: Option<PathBuf>,
        #[arg(long)]
        root_password_file: Option<PathBuf>,
    },
    #[command(about = "Deploy an application from a manifest, compose file or Quadlet file")]
    Deploy {
        #[arg(long)]
        level: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long, default_value = "toml")]
        format: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        version: String,
        #[arg(long, help = "Roll out with a canary and waves instead of at once")]
        release: bool,
        #[arg(long)]
        yes: bool,
    },
    #[command(about = "Let a guardian cell serve a cell in outage")]
    Failover {
        #[arg(long)]
        cell: String,
        #[arg(long)]
        guardian: String,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        split_confirmed: bool,
    },
    #[command(about = "Set your password and, optionally, a one-time code app")]
    Password {
        #[arg(long)]
        password_file: Option<PathBuf>,
        #[arg(long)]
        totp: bool,
    },
    #[command(
        about = "Store the keys of an S3 endpoint outside the comb, for off-site backups or a cell's external S3"
    )]
    S3Keys {
        #[arg(help = "Name of the keys; they are stored at shared/s3/<name>")]
        name: String,
        #[arg(long)]
        access_key: String,
        #[arg(long, help = "Read the secret key from this file instead of asking")]
        secret_key_file: Option<PathBuf>,
    },
    #[command(
        about = "Open a cell's off-site escrow (celliary-escrow/<cell>.json in an extra backup repository) with the root key and print its secrets"
    )]
    EscrowOpen {
        file: PathBuf,
        #[arg(long)]
        root_key: PathBuf,
        #[arg(long)]
        root_password_file: Option<PathBuf>,
    },
    #[command(about = "Sign an action with the root key and print the signature")]
    RootSign {
        file: PathBuf,
        #[arg(long)]
        root_key: PathBuf,
        #[arg(long)]
        root_password_file: Option<PathBuf>,
    },
    #[command(
        about = "Write Grafana provisioning for the GreptimeDB store: data source and dashboards"
    )]
    Grafana {
        #[arg(long, help = "GreptimeDB address as Grafana reaches it")]
        greptime: String,
        #[arg(long, default_value = "celliary")]
        database: String,
        #[arg(long, help = "Grafana provisioning folder")]
        out: PathBuf,
    },
    #[command(about = "Join a server over SSH with a key or provider password")]
    Join(JoinArgs),
    #[command(about = "Open the private graphical installer and panel launcher on this computer")]
    Setup {
        #[arg(
            long,
            help = "Directory with an existing inventory, plan, Linux agent and panel"
        )]
        kit: Option<PathBuf>,
        #[arg(long, help = "Print the private local URL without starting a browser")]
        no_open: bool,
    },
    #[command(about = "Upgrade Celliary on every server, cell by cell in waves")]
    Upgrade(upgrade::UpgradeArgs),
}

#[derive(clap::Args)]
struct JoinArgs {
    #[arg(long, help = "Address of the new server, as host or host:port for SSH")]
    address: String,
    #[arg(long, help = "Id of the new server, such as madrid-a-3")]
    server: String,
    #[arg(long, help = "Cell the server joins")]
    cell: String,
    #[arg(long, help = "Site of the cell the server stands in")]
    site: String,
    #[arg(
        long,
        default_value = "worker",
        help = "Comma-separated roles: voter, worker, entry, spare"
    )]
    roles: String,
    #[arg(long, default_value = "root")]
    ssh_user: String,
    #[arg(long, help = "Read the SSH password from this file instead of asking")]
    password_file: Option<PathBuf>,
    #[arg(long, help = "Expected SSH host key fingerprint (SHA256:...)")]
    host_key: Option<String>,
    #[arg(long, help = "Your SSH public key for the admin user")]
    admin_ssh_key: Option<PathBuf>,
    #[arg(
        long,
        help = "Private SSH key for admin verification (defaults to the path without .pub)"
    )]
    admin_identity: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "password_file",
        help = "Private SSH key for initial login instead of a password"
    )]
    identity: Option<PathBuf>,
    #[command(flatten)]
    policy: join::Policy,
    #[arg(long, help = "The celliary binary built for Linux")]
    binary: PathBuf,
    #[arg(long, help = "Agent addresses of the cell to start from")]
    bootstrap: Vec<String>,
    #[arg(
        long,
        help = "GreptimeDB address for the new server's metrics and logs"
    )]
    greptime: Option<String>,
    #[arg(long, help = "Do not ask before installing")]
    yes: bool,
}

fn read_secret(prompt: &str, file: Option<&Path>) -> Result<String, String> {
    match file {
        Some(p) => std::fs::read_to_string(p)
            .map(|s| s.trim_end_matches(['\r', '\n']).to_string())
            .map_err(|e| format!("cannot read {}: {e}", p.display())),
        None => rpassword::prompt_password(prompt).map_err(|e| e.to_string()),
    }
}

fn read_line(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut s = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut s)
        .map_err(|e| e.to_string())?;
    Ok(s.trim().to_string())
}

fn confirm(question: &str) -> Result<bool, String> {
    Ok(matches!(
        read_line(&format!("{question} [y/N] "))?
            .to_lowercase()
            .as_str(),
        "y" | "yes"
    ))
}

fn open_key_file(path: &Path, password_file: Option<&Path>) -> Result<KeyPair, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let kf = KeyFile::from_json(&text).map_err(|e| e.to_string())?;
    let password = if kf.is_encrypted() {
        Some(read_secret("Key file password: ", password_file)?)
    } else {
        None
    };
    kf.unlock(password.as_deref()).map_err(|e| e.to_string())
}

fn create_key_file(
    path: &Path,
    key: &KeyPair,
    password_file: Option<&Path>,
    no_password: bool,
) -> Result<(), String> {
    let password = if no_password {
        None
    } else {
        let p = read_secret("New key file password: ", password_file)?;
        if password_file.is_none() && read_secret("Repeat it: ", None)? != p {
            return Err("the passwords differ".into());
        }
        Some(p)
    };
    let kf = KeyFile::create(key, password.as_deref()).map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, kf.to_json().as_str()).map_err(|e| e.to_string())
}

fn status_mark(status: &str) -> &'static str {
    match status {
        "healthy" => "ok     ",
        "danger" => "DANGER ",
        "outage" => "OUTAGE ",
        _ => "?      ",
    }
}

async fn show_and_act(
    api: &Api,
    action: Value,
    yes: bool,
    split_confirmed: bool,
    root_sigs: Vec<String>,
) -> Result<(), String> {
    let p = api.preview(&action, split_confirmed).await?;
    println!("{}", action["type"].as_str().unwrap_or("action"));
    for c in p["consequences"].as_array().into_iter().flatten() {
        println!("  - {}", c.as_str().unwrap_or_default());
    }
    if let Some(e) = p["error"].as_str() {
        return Err(format!("not allowed: {e}"));
    }
    if p["needs_root"] == true && root_sigs.is_empty() {
        return Err("this action needs the root key: pass --root-key".into());
    }
    if p["needs_split_confirmation"] == true {
        return Err(format!(
            "cells {} are unreachable; repeat with --split-confirmed if you are sure",
            p["unreachable"]
        ));
    }
    if !yes && !confirm("Go ahead?")? {
        return Err("cancelled".into());
    }
    let r = api.act(&action, split_confirmed, root_sigs).await?;
    println!(
        "written as {} {}",
        r["entry"]["origin"].as_str().unwrap_or(""),
        r["entry"]["seq"]
    );
    if !r["undo"].is_null() {
        println!("undo with: {}", r["undo"]);
    }
    Ok(())
}

async fn run(cli: Cli) -> Result<(), String> {
    match cli.command {
        Command::Bootstrap(args) => bootstrap::run(args).await?,
        Command::Keygen {
            out,
            admin,
            password_file,
            no_password,
        } => {
            let key = KeyPair::generate();
            if admin {
                create_key_file(&out, &key, password_file.as_deref(), no_password)?;
            } else {
                write_key(&out, &key)?;
            }
            println!("{}", key.public_b64());
        }
        Command::Init {
            plan,
            root_key,
            root_password_file,
            owner_key,
            owner_password_file,
            out,
        } => {
            let text = std::fs::read_to_string(&plan)
                .map_err(|e| format!("cannot read {}: {e}", plan.display()))?;
            let mut plan: genesis::CombPlan =
                toml::from_str(&text).map_err(|e| format!("{}: {e}", plan.display()))?;
            if plan.owner_public_key.is_none() {
                let path = owner_key.ok_or("the plan names no owner_public_key: pass --owner-key to create or use the owner's key file")?;
                let key = if path.exists() {
                    open_key_file(&path, owner_password_file.as_deref())?
                } else {
                    let k = KeyPair::generate();
                    create_key_file(&path, &k, owner_password_file.as_deref(), false)?;
                    println!("created the owner's key file {}", path.display());
                    k
                };
                plan.owner_public_key = Some(key.public_b64());
            }
            let root = if root_key.exists() {
                open_key_file(&root_key, root_password_file.as_deref())?
            } else {
                let k = KeyPair::generate();
                create_key_file(&root_key, &k, root_password_file.as_deref(), false)?;
                println!(
                    "created root key {} ({})",
                    root_key.display(),
                    celliary_core::crypto::fingerprint(&k.public_b64())
                );
                k
            };
            let g = genesis::build(
                &plan,
                &root,
                celliary_core::hlc::TimeSource::now_ms(&celliary_core::hlc::SystemTime),
            )?;
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            std::fs::write(
                out.join("genesis.json"),
                serde_json::to_string_pretty(&g.entries).expect("entries serialize"),
            )
            .map_err(|e| e.to_string())?;
            for (server, key) in &g.server_keys {
                write_key(&out.join(format!("{server}.key")), key)?;
            }
            println!(
                "comb {} created: {} entries in {}",
                plan.comb,
                g.entries.len(),
                out.join("genesis.json").display()
            );
            println!("anchor (root public key): {}", root.public_b64());
        }
        Command::Agent { config, seed } => {
            let text = std::fs::read_to_string(&config)
                .map_err(|e| format!("cannot read {}: {e}", config.display()))?;
            let (cfg, unknown) = AgentConfig::from_toml_checked(&text)
                .map_err(|e| format!("{}: {e}", config.display()))?;
            for key in unknown {
                tracing::warn!(key = %key, "unknown key in the agent configuration; it is ignored");
            }
            let seed = match seed {
                Some(p) => {
                    serde_json::from_str(&std::fs::read_to_string(&p).map_err(|e| e.to_string())?)
                        .map_err(|e| format!("{}: {e}", p.display()))?
                }
                None => Vec::new(),
            };
            let started = celliary_agent::runtime::start(
                &cfg,
                Extras {
                    seed,
                    ..Extras::default()
                },
            )
            .await?;
            tracing::info!(agent = %started.agent_addr, panel = ?started.panel_addr, server = %started.node.server, "celliary agent started");
            tokio::signal::ctrl_c().await.map_err(|e| e.to_string())?;
        }
        Command::Demo {
            cells,
            panel_port,
            agent_port,
            ui,
            data,
            greptime,
        } => {
            demo::run(demo::DemoOptions {
                cells,
                panel_port,
                agent_port,
                ui_dir: ui,
                data_dir: data,
                greptime,
            })
            .await?;
        }
        Command::Login {
            api,
            admin,
            key_file,
            password_file,
            otp,
        } => {
            let client = Api::new(&api, None);
            let resp = match key_file {
                Some(path) => {
                    let key = open_key_file(&path, password_file.as_deref())?;
                    client.key_login(&admin, &key).await?
                }
                None => {
                    let password = read_secret("Password: ", password_file.as_deref())?;
                    match client
                        .post(
                            "/api/v1/login",
                            &json!({ "admin": admin, "password": password, "otp": otp }),
                        )
                        .await
                    {
                        Err(e) if e.contains("otp_required") => {
                            let code = read_line("One-time code: ")?;
                            client
                                .post(
                                    "/api/v1/login",
                                    &json!({ "admin": admin, "password": password, "otp": code }),
                                )
                                .await?
                        }
                        other => other?,
                    }
                }
            };
            client::save_session(&Session {
                api: client.base.clone(),
                admin,
                token: resp["token"].as_str().unwrap_or_default().to_string(),
                expires_ms: resp["expires_ms"].as_u64().unwrap_or(0),
            })?;
            println!("signed in to {}", client.base);
        }
        Command::Logout => {
            if let Ok(api) = Api::from_session() {
                let _ = api.post("/api/v1/logout", &json!({})).await;
            }
            client::forget_session();
            println!("signed out");
        }
        Command::Network => {
            let status = Api::from_session()?.get("/api/v1/net/status").await?;
            println!("{status:#}");
        }
        Command::Status => {
            let api = Api::from_session()?;
            let o = api.get("/api/v1/overview").await?;
            if o["split"]["split"] == true {
                println!("SPLIT: unreachable {}", o["split"]["unreachable"]);
            }
            for c in o["cells"].as_array().into_iter().flatten() {
                let reasons: Vec<&str> = c["reasons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r["text"].as_str())
                    .collect();
                println!(
                    "{}{:<12} {:<14} servers {}/{}  capacity {}%  {}",
                    status_mark(c["status"].as_str().unwrap_or("")),
                    c["id"].as_str().unwrap_or(""),
                    c["city"].as_str().unwrap_or(""),
                    c["servers_up"],
                    c["servers_total"],
                    c["capacity_percent"],
                    reasons.join("; ")
                );
            }
            for a in o["alerts"].as_array().into_iter().flatten() {
                println!(
                    "alert {:<8} {}",
                    a["severity"].as_str().unwrap_or(""),
                    a["text"].as_str().unwrap_or("")
                );
            }
        }
        Command::Journal { limit, kind } => {
            let api = Api::from_session()?;
            let mut path = format!("/api/v1/journal?limit={limit}");
            if let Some(k) = kind {
                path.push_str(&format!("&kind={k}"));
            }
            let page = api.get(&path).await?;
            for row in page["entries"].as_array().into_iter().flatten() {
                let e = &row["entry"];
                println!(
                    "{} {:<20} {:<28} {}{}",
                    e["hlc"]["wall_ms"],
                    e["action"]["type"].as_str().unwrap_or(""),
                    e["author"].to_string(),
                    if row["committed"] == true {
                        ""
                    } else {
                        "pending "
                    },
                    row["rejected"]
                        .as_str()
                        .map(|r| format!("rejected: {r}"))
                        .unwrap_or_default()
                );
            }
        }
        Command::Act {
            file,
            yes,
            split_confirmed,
            root_key,
            root_password_file,
        } => {
            let text = if file.as_os_str() == "-" {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
                    .map_err(|e| e.to_string())?;
                s
            } else {
                std::fs::read_to_string(&file).map_err(|e| e.to_string())?
            };
            let action: Action =
                serde_json::from_str(&text).map_err(|e| format!("not an action: {e}"))?;
            let sigs = match root_key {
                Some(k) => vec![celliary_core::root_sign(
                    &open_key_file(&k, root_password_file.as_deref())?,
                    &action,
                )],
                None => Vec::new(),
            };
            show_and_act(
                &Api::from_session()?,
                serde_json::to_value(&action).expect("action serializes"),
                yes,
                split_confirmed,
                sigs,
            )
            .await?;
        }
        Command::Deploy {
            level,
            file,
            format,
            name,
            version,
            release,
            yes,
        } => {
            let api = Api::from_session()?;
            let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
            let name = name.unwrap_or_else(|| {
                file.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "app".into())
            });
            let checked = celliary_agent::runtime::check_manifest(&format, &name, &text);
            for k in ["errors", "warnings", "notes"] {
                for m in checked[k].as_array().into_iter().flatten() {
                    println!("{}: {}", &k[..k.len() - 1], m.as_str().unwrap_or_default());
                }
            }
            if checked["ok"] != true {
                return Err("the manifest has errors".into());
            }
            let app = checked["app"].as_str().unwrap_or(&name).to_string();
            let deploy = json!({ "type": "app_deploy", "level": level, "app": app, "manifest": checked["manifest"], "version": version });
            if release {
                let p = api.preview(&deploy, false).await?;
                if let Some(e) = p["error"].as_str() {
                    return Err(format!("not allowed: {e}"));
                }
                let start = json!({ "type": "release_start", "release": ObjectId::generate("rel"), "level": level, "app": app, "version": version, "from_version": null });
                show_and_act(&api, start, yes, false, Vec::new()).await?;
            }
            show_and_act(&api, deploy, yes || release, false, Vec::new()).await?;
        }
        Command::Failover {
            cell,
            guardian,
            yes,
            split_confirmed,
        } => {
            let api = Api::from_session()?;
            show_and_act(
                &api,
                json!({ "type": "guardian_takeover", "cell": cell, "guardian": guardian }),
                yes,
                split_confirmed,
                Vec::new(),
            )
            .await?;
        }
        Command::Password {
            password_file,
            totp,
        } => {
            let session = client::load_session()?;
            let api = Api::from_session()?;
            let password = read_secret("New password: ", password_file.as_deref())?;
            if password_file.is_none() && read_secret("Repeat it: ", None)? != password {
                return Err("the passwords differ".into());
            }
            if password.chars().count() < 12 {
                return Err("use at least 12 characters".into());
            }
            let admin = AdminId::new(session.admin.clone()).map_err(|e| e.to_string())?;
            let sealed = if totp {
                let secret = TotpSecret::generate();
                let t = Totp::new(TotpSecret::from_bytes(secret.expose()));
                println!(
                    "Add this to your authenticator app:\n{}",
                    t.uri("Celliary", admin.as_str()).as_str()
                );
                let code = read_line("Code from the app: ")?;
                let now =
                    celliary_core::hlc::TimeSource::now_ms(&celliary_core::hlc::SystemTime) / 1000;
                t.verify(&code, now, None)
                    .map_err(|_| "the code does not match; nothing was changed".to_string())?;
                Some(seal_totp(&password, &secret, &admin).map_err(|e| e.to_string())?)
            } else {
                None
            };
            let phc = hash_password(&password).map_err(|e| e.to_string())?;
            let action = json!({ "type": "admin_credentials", "admin": admin, "public_key": null, "password_phc": phc, "totp_sealed": sealed });
            api.act(&action, false, Vec::new()).await?;
            println!("password set; sign in again");
            client::forget_session();
        }
        Command::S3Keys {
            name,
            access_key,
            secret_key_file,
        } => {
            let api = Api::from_session()?;
            let secret_key = read_secret("Secret key: ", secret_key_file.as_deref())?;
            let done = api
                .put(
                    &format!("/api/v1/s3-keys/{name}"),
                    &json!({ "access_key": access_key, "secret_key": secret_key }),
                )
                .await?;
            println!(
                "stored at {} in cells {}",
                done["secret_ref"].as_str().unwrap_or("?"),
                done["cells"]["written"]
            );
            if let Some(failed) = done["cells"]["failed"]
                .as_object()
                .filter(|f| !f.is_empty())
            {
                println!("not stored in: {}", Value::Object(failed.clone()));
            }
        }
        Command::EscrowOpen {
            file,
            root_key,
            root_password_file,
        } => {
            let escrow: celliary_services::offsite::Escrow =
                serde_json::from_str(&std::fs::read_to_string(&file).map_err(|e| e.to_string())?)
                    .map_err(|e| format!("{} is not an escrow file: {e}", file.display()))?;
            let key = open_key_file(&root_key, root_password_file.as_deref())?;
            let contents = celliary_services::offsite::open(&escrow, &key)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&contents).map_err(|e| e.to_string())?
            );
        }
        Command::RootSign {
            file,
            root_key,
            root_password_file,
        } => {
            let action: Action =
                serde_json::from_str(&std::fs::read_to_string(&file).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            println!(
                "{}",
                celliary_core::root_sign(
                    &open_key_file(&root_key, root_password_file.as_deref())?,
                    &action
                )
            );
        }
        Command::Grafana {
            greptime,
            database,
            out,
        } => {
            let datasources = celliary_obs::grafana_datasources_yaml(&greptime, &database)
                .map_err(|e| e.to_string())?;
            let write = |path: PathBuf, text: String| -> Result<(), String> {
                std::fs::create_dir_all(path.parent().expect("file has a folder"))
                    .map_err(|e| e.to_string())?;
                std::fs::write(&path, text)
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))
            };
            write(out.join("datasources").join("celliary.yaml"), datasources)?;
            write(
                out.join("dashboards").join("celliary.yaml"),
                "apiVersion: 1
providers:
  - name: celliary
    folder: Celliary
    type: file
    disableDeletion: true
    options:
      path: /etc/grafana/provisioning/dashboards
"
                .into(),
            )?;
            write(
                out.join("dashboards").join("cell-overview.json"),
                serde_json::to_string_pretty(&celliary_obs::cell_overview_dashboard())
                    .expect("dashboard serializes"),
            )?;
            write(
                out.join("dashboards").join("apm.json"),
                serde_json::to_string_pretty(&celliary_obs::apm_dashboard())
                    .expect("dashboard serializes"),
            )?;
            println!("Grafana provisioning written to {}", out.display());
        }
        Command::Upgrade(args) => upgrade::run(args).await?,
        Command::Join(args) => enroll(args, &Api::from_session()?, None).await?,
        Command::Setup { kit, no_open } => bootstrap::wizard::serve(kit, no_open).await?,
    }
    Ok(())
}

struct PrivateJoin {
    check: bool,
    private_ip: std::net::Ipv4Addr,
    password: Option<zeroize::Zeroizing<String>>,
    ui: Option<Vec<u8>>,
    require_mount: bool,
    extension: Option<bootstrap::wizard::mesh::Extension>,
}

async fn enroll(args: JoinArgs, api: &Api, private: Option<PrivateJoin>) -> Result<(), String> {
    let JoinArgs {
        address,
        server,
        cell,
        site,
        roles,
        ssh_user,
        password_file,
        host_key,
        admin_ssh_key,
        admin_identity,
        identity,
        policy,
        binary,
        bootstrap,
        greptime,
        yes,
    } = args;
    let roles_list: Vec<String> = roles
        .split(',')
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    for r in &roles_list {
        genesis::role(r)?;
    }
    let state = api.get("/api/v1/state").await?;
    let anchor = state["comb"]["root_public"]
        .as_str()
        .ok_or("the comb has no root key yet")?
        .to_string();
    let peers: Vec<String> = state["servers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, s)| s["cell"] == cell.as_str())
        .filter_map(|(_, s)| s["address"].as_str().map(String::from))
        .collect();
    let greptime = greptime.or_else(|| {
        let mut voters: Vec<(&String, &Value)> = state["servers"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, s)| s["cell"] == cell.as_str())
            .filter(|(_, s)| {
                s["roles"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|x| x == "voter"))
            })
            .collect();
        voters.sort_by_key(|(id, _)| id.as_str());
        voters.first().and_then(|(_, s)| {
            let host = s["address"].as_str()?.split(':').next()?.to_string();
            Some(format!("http://{host}:4000"))
        })
    });
    let key_path = admin_identity
        .or_else(|| {
            admin_ssh_key
                .as_ref()
                .filter(|p| p.extension().is_some_and(|v| v == "pub"))
                .map(|p| p.with_extension(""))
        })
        .or_else(|| identity.clone())
        .ok_or("supply --admin-identity for SSH verification")?;
    let key = join::identity(&key_path)?;
    if let Some(path) = admin_ssh_key {
        let public = russh::keys::load_public_key(&path).map_err(|e| e.to_string())?;
        if public.key_data() != key.public_key().key_data() {
            return Err("admin public key and private identity do not match".into());
        }
    }
    let bin =
        std::fs::read(&binary).map_err(|e| format!("cannot read {}: {e}", binary.display()))?;
    let password;
    let auth = if let Some(path) = identity {
        join::Auth::Key(join::identity(&path)?)
    } else if let Some(pw) = private.as_ref().and_then(|p| p.password.as_ref()) {
        join::Auth::Password(pw)
    } else {
        if host_key.is_none() {
            return Err("pin --host-key before sending a password".into());
        }
        password = read_secret(
            &format!("Password of {ssh_user}@{address}: "),
            password_file.as_deref(),
        )?;
        join::Auth::Password(&password)
    };
    let ssh = join::Ssh::connect(&address, &ssh_user, auth, host_key).await?;
    println!("connected; host key {}", ssh.fingerprint);
    let facts = join::parse_facts(&ssh.must(join::FACTS, None).await?)?;
    println!(
        "{} with {} CPU, {} MB memory, {} GB disk, virtualisation {}",
        facts.os, facts.cpu, facts.memory_mb, facts.disk_gb, facts.virt
    );
    let pending = "test ! -e /var/lib/celliary/node.key && test ! -e /etc/celliary/agent.toml";
    ssh.must(pending, None).await?;
    let mut mesh = None;
    let host = if let Some(p) = &private {
        if peers.is_empty()
            || state["servers"].get(&server).is_some()
            || state["sites"][&site]["cell"] != cell
        {
            return Err("Select an existing cell and site, and an unused server ID.".into());
        }
        let ip = p.private_ip.to_string();
        if !p.private_ip.is_private()
            || state["servers"]
                .as_object()
                .is_some_and(|ss| ss.values().any(|s| s["address"] == ip))
        {
            return Err("An unused private IPv4 address is required.".into());
        }
        if let Some(extension) = &p.extension {
            let network = extension
                .inspect(&state, &cell, &key, &address, p.private_ip)
                .await?;
            network.check_transport(&ssh, policy.max_rtt_ms).await?;
            mesh = Some(network);
        } else {
            ssh.must(&format!("ip -4 -o address show | grep -Fq ' {ip}/'"), None)
                .await
                .map_err(
                    |_| "Connect this host to the cell network first. Its private IP is missing.",
                )?;
        }
        if p.require_mount {
            ssh.must("mountpoint -q /var/lib/celliary", None).await?;
        }
        if !bin.starts_with(b"\x7fELF") {
            return Err("Select a Linux agent executable.".into());
        }
        ip
    } else {
        address.split(':').next().unwrap_or(&address).to_string()
    };
    if mesh.is_none() {
        join::check_rtt(&ssh, &peers, policy.max_rtt_ms).await?;
    }
    if let Some(options) = &private {
        let action = json!({"type":"server_join","server":server,"cell":cell,"site":site,"address":host,"roles":roles_list,
                "public_key":KeyPair::generate().public_b64(),"os":facts.os,"cpu":facts.cpu,"memory_mb":facts.memory_mb,"disk_gb":facts.disk_gb});
        let preview = api.preview(&action, false).await?;
        if preview["error"].is_string()
            || preview["needs_root"] == true
            || preview["needs_split_confirmation"] == true
        {
            return Err(format!(
                "Server admission requires review. {}",
                preview["error"]
            ));
        }
        if options.check {
            return Ok(());
        }
    }
    if !yes
        && !confirm(&format!(
            "Install Celliary on {address} as {server} in {cell}/{site}?"
        ))?
    {
        return Err("cancelled".into());
    }
    if private.is_some() {
        ssh.must(bootstrap::PACKAGES, None).await?;
        if let Some(ref network) = mesh {
            network.apply(&ssh).await?;
            join::check_rtt(&ssh, &peers, policy.max_rtt_ms).await?;
        }
    }
    access::prepare(&ssh, &address, &key, policy.ssh_policy).await?;
    ssh.must("install -d -m 755 /usr/local/bin /etc/celliary /var/lib/celliary && cat > /usr/local/bin/celliary.new && chmod 755 /usr/local/bin/celliary.new && mv /usr/local/bin/celliary.new /usr/local/bin/celliary", Some(&bin)).await?;
    let public_key = ssh.must("test -f /var/lib/celliary/node.key && echo exists || /usr/local/bin/celliary keygen --out /var/lib/celliary/node.key", None).await?;
    let public_key = if public_key.trim() == "exists" {
        return Err("this server already has a Celliary node key; remove it first".into());
    } else {
        public_key.trim().to_string()
    };

    let mut cfg = AgentConfig {
        server: server.clone(),
        cell: cell.clone(),
        anchor,
        key_file: PathBuf::from("/var/lib/celliary/node.key"),
        data_dir: PathBuf::from("/var/lib/celliary"),
        listen: format!("0.0.0.0:{}", celliary_agent::config::DEFAULT_AGENT_PORT),
        panel_listen: roles_list
            .iter()
            .any(|r| r == "voter")
            .then(|| format!("0.0.0.0:{}", celliary_agent::config::DEFAULT_PANEL_PORT)),
        ui_dir: Some(PathBuf::from("/usr/local/share/celliary/ui")),
        bootstrap: if bootstrap.is_empty() {
            peers.clone()
        } else {
            bootstrap
        },
        etcd: Vec::new(),
        greptime,
        runner: celliary_agent::RunnerKind::Podman,
        unit_dir: PathBuf::from("/etc/containers/systemd"),
        apply_firewall: true,
        repair_clock: true,
        timing: Default::default(),
        ..AgentConfig::defaults()
    };
    if let Some(p) = &private {
        cfg.listen = format!("{}:7401", p.private_ip);
        cfg.apply_firewall = false;
        cfg.net.enabled = false;
        if cfg.panel_listen.is_some() {
            cfg.panel_listen = Some("127.0.0.1:7400".into());
            if let Some(bytes) = &p.ui {
                bootstrap::install_ui(&ssh, bytes).await?;
            }
        }
    }
    access::configure(&mut cfg, policy.ssh_policy);
    ssh.must(
        "umask 077; cat > /etc/celliary/agent.toml",
        Some(cfg.to_toml().as_bytes()),
    )
    .await?;
    let ansible = ssh.must(&join::install_packages(), None).await?;
    println!("{}", ansible.trim());
    let mut unit = if private.as_ref().is_some_and(|p| p.require_mount) {
        join::agent_unit().replace("[Unit]","[Unit]\nRequiresMountsFor=/var/lib/celliary\nConditionPathIsMountPoint=/var/lib/celliary")
    } else {
        join::agent_unit().into()
    };
    if mesh.is_some() {
        unit = unit.replace(
            "[Unit]",
            "[Unit]\nRequires=wg-quick@wg-mesh.service\nAfter=wg-quick@wg-mesh.service",
        );
    }
    ssh.must(
        "cat > /etc/systemd/system/celliary-agent.service",
        Some(unit.as_bytes()),
    )
    .await?;
    let join_action = json!({
        "type": "server_join", "server": server, "cell": cell, "site": site, "address": host,
        "roles": roles_list, "public_key": public_key, "os": facts.os, "cpu": facts.cpu, "memory_mb": facts.memory_mb, "disk_gb": facts.disk_gb,
    });
    show_and_act(api, join_action, true, false, Vec::new()).await?;
    ssh.must(
        "systemctl daemon-reload && systemctl enable --now celliary-agent",
        None,
    )
    .await?;
    if private.is_some() {
        bootstrap::check_health(&ssh, &server, &cell, &host, 1).await?;
    }
    println!("{server} joined");
    Ok(())
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = if cfg!(windows) && std::env::args_os().len() == 1 {
        Cli {
            command: Command::Setup {
                kit: None,
                no_open: false,
            },
        }
    } else {
        Cli::parse()
    };
    if let Err(e) = run(cli).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
