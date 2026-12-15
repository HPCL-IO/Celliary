//! Shared connection lifecycle for native desktop launchers.
use super::{Connected, connect, profile, show};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Action {
    Open,
    Switch,
    Exit,
}

pub(super) trait Desktop {
    async fn choose(&mut self) -> Option<PathBuf>;
    async fn choose_identity(&mut self) -> Option<PathBuf>;
    async fn retry(&mut self, error: &str) -> bool;
    async fn notify(&mut self, error: &str);
    async fn status(&mut self, text: &str);
    async fn next_action(&mut self) -> Action;
}

async fn open(
    ui: &mut impl Desktop,
    file: &Path,
    remember: bool,
) -> Result<Option<Connected>, String> {
    let mut profile = profile::Profile::metadata(file)?;
    let relocate = !profile.identity.is_absolute() || !profile.identity.is_file();
    if relocate {
        let Some(key) = ui.choose_identity().await else {
            return Ok(None);
        };
        if !key.is_absolute() || !key.is_file() {
            return Err("Select the local operator SSH private key.".into());
        }
        profile.identity = key;
    }
    connect(&profile, remember || (relocate && file == profile::saved()))
        .await
        .map(Some)
}

pub(super) async fn serve(mut ui: impl Desktop, mut path: Option<PathBuf>, mut remember: bool) {
    let mut current: Option<Connected> = None;
    let mut action = Action::Open;
    while action != Action::Exit {
        let pick = action == Action::Switch || path.is_none();
        let selection = if pick {
            ui.choose().await
        } else {
            path.clone()
        };
        if let Some(file) = selection {
            let ready = match &current {
                Some(link) if !pick => link.tunnel.verify().await.is_ok(),
                _ => false,
            };
            if !ready {
                ui.status("Connecting").await;
                match open(&mut ui, &file, pick || remember).await {
                    Ok(None) => {
                        let Some(old) = &current else { return };
                        ui.status(&old.server).await;
                        action = ui.next_action().await;
                        continue;
                    }
                    Ok(Some(panel)) => {
                        current = Some(panel);
                        path = Some(if pick || remember {
                            profile::saved()
                        } else {
                            file
                        });
                        remember = false;
                    }
                    Err(error) => {
                        if ui.retry(&error).await {
                            action = Action::Switch;
                            continue;
                        }
                        if let Some(old) = &current {
                            ui.status(&old.server).await;
                            action = ui.next_action().await;
                            continue;
                        }
                        return;
                    }
                }
            }
            if let Some(panel) = &current {
                ui.status(&panel.server).await;
                if let Err(error) = show(panel) {
                    ui.notify(&error).await;
                }
            }
        } else if current.is_none() {
            return;
        } else if let Some(old) = &current {
            ui.status(&old.server).await;
        }
        action = ui.next_action().await;
    }
}
