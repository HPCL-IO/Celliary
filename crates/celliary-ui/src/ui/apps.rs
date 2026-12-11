use crate::api::{self, ApiErr};
use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
struct Check {
    ok: bool,
    errors: Vec<String>,
    warnings: Vec<String>,
    notes: Vec<String>,
    manifest: Option<String>,
    app: Option<String>,
    version: Option<String>,
}

fn strings(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|x| match x {
                    Value::String(s) => s.clone(),
                    o => {
                        let msg = text(o, &["message", "text", "error"]);
                        let at = text(o, &["path", "field", "line"]);
                        if at.is_empty() {
                            msg
                        } else {
                            format!("{at}: {msg}")
                        }
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_check(v: &Value) -> Check {
    let errors = strings(v, "errors");
    Check {
        ok: v
            .get("ok")
            .and_then(Value::as_bool)
            .unwrap_or(errors.is_empty()),
        errors,
        warnings: strings(v, "warnings"),
        notes: strings(v, "notes"),
        manifest: v
            .get("manifest")
            .and_then(Value::as_str)
            .map(str::to_string),
        app: v.get("app").and_then(Value::as_str).map(str::to_string),
        version: v.get("version").and_then(Value::as_str).map(str::to_string),
    }
}

const SAMPLE_TOML: &str = "[app]\nname = \"notes\"\nversion = \"1.0.0\"\n\n[component.web]\nimage = \"registry.example.org/notes/web@sha256:4f1c\"\nports = { http = 8080 }\nhealth = \"/healthz\"\ncopies = 2\n\n[database.main]\nengine = \"postgres\"\n";
const SAMPLE_COMPOSE: &str = "services:\n  web:\n    image: registry.example.org/notes/web:1.0.0\n    ports:\n      - \"8080:8080\"\n  worker:\n    image: registry.example.org/notes/worker:1.0.0\n";
const SAMPLE_QUADLET: &str = "[Unit]\nDescription=Notes\n\n[Container]\nContainerName=notes\nImage=registry.example.org/notes/web:1.0.0\nPublishPort=8080:8080\nHealthCmd=curl -f http://localhost:8080/healthz\n";

#[component]
pub fn AppsPage() -> impl IntoView {
    let c = ctx();
    let levels = Memo::new(move |_| {
        c.state.with(|s| {
            let mut l: Vec<LevelInfo> = s
                .as_ref()
                .map(|s| s.levels.values().cloned().collect())
                .unwrap_or_default();
            l.sort_by(|a, b| b.priority.cmp(&a.priority).then(a.id.cmp(&b.id)));
            l
        })
    });
    let deploy_open = RwSignal::new(false);
    let deploy_level = RwSignal::new(String::new());
    let deploy_text = RwSignal::new(String::new());
    let deploy_app = RwSignal::new(String::new());
    let deploy_release = RwSignal::new(false);
    let open_deploy = Callback::new(move |(level, app, manifest): (String, String, String)| {
        deploy_release.set(!app.is_empty());
        deploy_level.set(level);
        deploy_app.set(app);
        deploy_text.set(manifest);
        deploy_open.set(true);
        focus_id("deploy-title");
    });
    let has_prod = Memo::new(move |_| {
        levels.with(|l| {
            l.iter()
                .any(|x| x.id == "production" || x.kind.kind == "production")
        })
    });
    view! {
        <Page
            title="Levels and applications"
            sub="Each level is a separate world: its own apps, databases and domains."
            actions=ViewFn::from(move || view! {
                <button class="btn sm" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::level_create(&st, None)) }><Icon name="plus" />"Level"</button>
                <Show when=move || has_prod.get()>
                    <button class="btn sm" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::level_create(&st, Some("production"))) }><Icon name="copy" />"Staging from production"</button>
                </Show>
                <button class="btn sm primary" on:click=move |_| open_deploy.run((String::new(), String::new(), String::new()))><Icon name="box" />"Deploy"</button>
            })
        >
            <Show when=move || deploy_open.get()>
                <Deploy open=deploy_open level=deploy_level app=deploy_app text=deploy_text release=deploy_release />
            </Show>
            {move || {
                if c.state.with(|s| s.is_none()) {
                    return view! { <Skeleton lines=6 block=true /> }.into_any();
                }
                if levels.with(|l| l.is_empty()) {
                    return view! {
                        <Empty title="No levels yet" text="Create a production level, then deploy an application into it." icon="layers" />
                    }.into_any();
                }
                view! {
                    <div class="levels">
                        <For each=move || levels.get() key=|l| l.id.clone() let:level>
                            <LevelCard level=level open_deploy=open_deploy />
                        </For>
                    </div>
                }.into_any()
            }}
        </Page>
    }
}

#[component]
fn LevelCard(level: LevelInfo, open_deploy: Callback<(String, String, String)>) -> impl IntoView {
    let c = ctx();
    let lid = level.id.clone();
    let apps = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .and_then(|s| s.apps.get(&lid))
                .map(|m| m.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let lid2 = level.id.clone();
    let live = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.releases
                        .values()
                        .filter(|r| {
                            r.level == lid2
                                && !matches!(r.state.state.as_str(), "done" | "rolled_back")
                        })
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    let kind = match (level.kind.kind.as_str(), &level.kind.from) {
        ("staging", Some(f)) => format!("Staging of {f}"),
        (k, _) => fmt::title(k),
    };
    let lid3 = level.id.clone();
    let lid4 = level.id.clone();
    view! {
        <article class="card level" aria-label=format!("Level {}", level.name)>
            <header class="card-head">
                <Icon name="layers" />
                <h2>{level.name.clone()}</h2>
                <Chip text=kind tone=if level.kind.kind == "production" { "accent" } else { "" } />
                <span class="grow"></span>
                <span class="muted small">{format!("priority {} · {}% of resources", level.priority, level.resource_share)}{level.domain_prefix.clone().map(|p| format!(" · domains {p}.*"))}</span>
                <button class="icon-btn sm" aria-label=format!("Remove level {}", level.id) title="Remove level" on:click=move |_| c.open(acts::remove_level(&lid4))><Icon name="trash" /></button>
            </header>
            {move || {
                let list = apps.get();
                if list.is_empty() {
                    let l = lid3.clone();
                    return view! {
                        <div class="card-empty">
                            <p class="muted">"No applications in this level."</p>
                            <button class="btn sm" on:click=move |_| open_deploy.run((l.clone(), String::new(), String::new()))>"Deploy one"</button>
                        </div>
                    }.into_any();
                }
                view! {
                    <div class="table-wrap">
                        <table class="table" aria-label=format!("Applications in {}", lid3)>
                            <thead><tr>
                                <th scope="col">"Application"</th><th scope="col">"Version"</th><th scope="col">"Deployed"</th><th scope="col">"Release"</th><th scope="col" class="r"><span class="sr">"Actions"</span></th>
                            </tr></thead>
                            <tbody>
                                {list.into_iter().map(|a| {
                                    let rel = live.with(|l| l.iter().find(|r| r.app == a.app).cloned());
                                    let (l2, a2, m2) = (a.level.clone(), a.app.clone(), a.manifest.clone());
                                    let (l3, a3) = (a.level.clone(), a.app.clone());
                                    view! {
                                        <tr>
                                            <td><span class="strong">{a.app.clone()}</span></td>
                                            <td class="mono nowrap">{a.version.clone()}{a.previous_version.clone().map(|p| view! { <span class="muted small hide-phone">{format!(" from {p}")}</span> })}</td>
                                            <td class="muted">{move || fmt::ago(a.deployed.wall_ms, c.clock.get())}</td>
                                            <td>{match rel {
                                                Some(r) => view! { <button class="link" on:click=move |_| c.go(Route::Releases)>{crate::ui::releases::state_text(&r.state)}</button> }.into_any(),
                                                None => view! { <span class="muted">"—"</span> }.into_any(),
                                            }}</td>
                                            <td class="r nowrap">
                                                <button class="btn sm" on:click=move |_| open_deploy.run((l2.clone(), a2.clone(), m2.clone()))><Icon name="release" />"Release"</button>
                                                <button class="icon-btn sm" aria-label=format!("Remove {}", a3) title="Remove" on:click=move |_| c.open(acts::remove_app(&l3, &a3))><Icon name="trash" /></button>
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }.into_any()
            }}
        </article>
    }
}

#[component]
fn Deploy(
    open: RwSignal<bool>,
    level: RwSignal<String>,
    app: RwSignal<String>,
    text: RwSignal<String>,
    release: RwSignal<bool>,
) -> impl IntoView {
    let c = ctx();
    let format = RwSignal::new("toml");
    let version = RwSignal::new(String::new());
    let check: RwSignal<Option<Result<Check, ApiErr>>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    let levels = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .map(|s| {
                    s.levels
                        .values()
                        .map(|l| (l.id.clone(), l.name.clone()))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
    });
    if level.get_untracked().is_empty()
        && let Some((id, _)) = levels.get_untracked().first()
    {
        level.set(id.clone());
    }
    Effect::new(move |_| {
        text.track();
        format.track();
        check.set(None);
    });
    let run_check = move || {
        let body = json!({ "format": format.get_untracked(), "name": if app.get_untracked().is_empty() { "app".to_string() } else { app.get_untracked() }, "text": text.get_untracked() });
        busy.set(true);
        spawn_local(async move {
            let r = api::post::<Value>("/manifests/validate", &body)
                .await
                .map(|v| parse_check(&v));
            if let Ok(ch) = &r {
                if app.get_untracked().is_empty()
                    && let Some(a) = &ch.app
                {
                    app.set(a.clone());
                }
                if version.get_untracked().is_empty()
                    && let Some(v) = ch
                        .version
                        .clone()
                        .or_else(|| ch.manifest.as_deref().and_then(find_version))
                {
                    version.set(v);
                }
            }
            busy.set(false);
            check.set(Some(r));
        });
    };
    let can_deploy = Memo::new(move |_| match check.get() {
        Some(Ok(ch)) => ch.ok,
        Some(Err(e)) => e.unavailable(),
        None => false,
    });
    let deploy = move |_| {
        let manifest = match check.get_untracked() {
            Some(Ok(ch)) => ch.manifest.unwrap_or_else(|| text.get_untracked()),
            _ => text.get_untracked(),
        };
        let (l, a, v) = (
            level.get_untracked(),
            app.get_untracked().trim().to_string(),
            version.get_untracked().trim().to_string(),
        );
        if a.is_empty() || v.is_empty() || l.is_empty() {
            c.toast(
                Tone::Bad,
                "Name the level, the application and the version.",
                None,
                None,
            );
            return;
        }
        if release.get_untracked() {
            c.open(acts::deploy_released(&l, &a, &manifest, &v));
        } else {
            c.open(acts::deploy(&l, &a, &manifest, &v));
        }
    };
    let sample = move |_| {
        text.set(
            match format.get_untracked() {
                "compose" => SAMPLE_COMPOSE,
                "quadlet" => SAMPLE_QUADLET,
                _ => SAMPLE_TOML,
            }
            .to_string(),
        );
        if app.get_untracked().is_empty() {
            app.set("notes".into());
        }
        if version.get_untracked().is_empty() {
            version.set("1.0.0".into());
        }
    };
    view! {
        <section class="card deploy" aria-labelledby="deploy-title">
            <header class="card-head">
                <Icon name="box" />
                <h2 id="deploy-title" tabindex="-1">"Deploy an application"</h2>
                <span class="grow"></span>
                <button class="icon-btn sm" aria-label="Close" on:click=move |_| open.set(false)><Icon name="x" /></button>
            </header>
            <div class="deploy-grid">
                <div class="field">
                    <label for="dp-level">"Level"</label>
                    <select id="dp-level" prop:value=move || level.get() on:change=move |e| level.set(event_target_value(&e))>
                        {move || levels.get().into_iter().map(|(id, name)| view! { <option value=id.clone() selected=level.get_untracked() == id>{name}</option> }).collect_view()}
                    </select>
                </div>
                <div class="field">
                    <label for="dp-app">"Application"</label>
                    <input id="dp-app" class="mono" type="text" spellcheck="false" autocomplete="off" prop:value=move || app.get() on:input=move |e| app.set(event_target_value(&e)) />
                </div>
                <div class="field">
                    <label for="dp-version">"Version"</label>
                    <input id="dp-version" class="mono" type="text" spellcheck="false" autocomplete="off" prop:value=move || version.get() on:input=move |e| version.set(event_target_value(&e)) />
                </div>
            </div>
            <Tabs label="Manifest format" tabs=vec![("toml", "Celliary TOML".to_string()), ("compose", "Docker Compose".to_string()), ("quadlet", "Quadlet".to_string())] active=format />
            <div class="field">
                <label for="dp-text" class="sr">"Manifest"</label>
                <textarea
                    id="dp-text"
                    class="mono code"
                    rows="14"
                    spellcheck="false"
                    placeholder="Paste the manifest here"
                    prop:value=move || text.get()
                    on:input=move |e| text.set(event_target_value(&e))
                ></textarea>
                <p class="hint">
                    "Compose files and Quadlet units are converted to a Celliary manifest. "
                    <button class="link" on:click=sample>"Insert an example"</button>
                </p>
            </div>
            <label class="check-inline">
                <input type="checkbox" prop:checked=move || release.get() on:change=move |e| release.set(event_target_checked(&e)) />
                <span>"Roll out with a canary release: one server first, then the rest of the home cell, then the other cells. Off: every server switches at once."</span>
            </label>
            {move || check.get().map(|r| match r {
                Ok(ch) => view! { <CheckView ch=ch /> }.into_any(),
                Err(e) if e.unavailable() => view! {
                    <div class="note info"><Icon name="info" /><p>"Manifest checks are not configured on this panel. The comb checks the manifest when you deploy."</p></div>
                }.into_any(),
                Err(e) => view! { <div class="inline-error" role="alert"><Icon name="danger" /><p>{e.text()}</p></div> }.into_any(),
            })}
            <footer class="card-foot">
                <button class="btn" disabled=move || busy.get() || text.with(|t| t.trim().is_empty()) on:click=move |_| run_check()>
                    <Icon name="check" />{move || if busy.get() { "Checking…" } else { "Check" }}
                </button>
                <button class="btn primary" disabled=move || !can_deploy.get() on:click=deploy title="Check the manifest first">
                    <Icon name="arrow" />"Review and deploy"
                </button>
            </footer>
        </section>
    }
}

fn find_version(m: &str) -> Option<String> {
    m.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "version").then(|| v.trim().trim_matches('"').to_string())
    })
}

#[component]
fn CheckView(ch: Check) -> impl IntoView {
    let list = |items: Vec<String>, cls: &'static str, icon: &'static str, title: &'static str| {
        (!items.is_empty()).then(|| view! {
            <div class=format!("check-group {cls}")>
                <p class="check-title"><Icon name=icon />{format!("{title} ({})", items.len())}</p>
                <ul>{items.into_iter().map(|i| view! { <li>{i}</li> }).collect_view()}</ul>
            </div>
        })
    };
    let summary = if ch.ok {
        if ch.warnings.is_empty() {
            "The manifest is valid."
        } else {
            "Valid, with warnings."
        }
    } else {
        "Fix the errors before deploying."
    };
    view! {
        <div class="check-result" role="status">
            <p class=if ch.ok { "check-summary ok-text" } else { "check-summary bad-text" }>
                <Icon name=if ch.ok { "check" } else { "danger" } />{summary}
            </p>
            {list(ch.errors, "errors", "danger", "Errors")}
            {list(ch.warnings, "warnings", "info", "Warnings")}
            {list(ch.notes, "notes", "spark", "Notes")}
        </div>
    }
}
