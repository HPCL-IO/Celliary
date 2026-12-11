use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::parts::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use serde_json::Value;
use std::collections::BTreeMap;

const SECRET_KINDS: &[&str] = &[
    "secret_set",
    "secret_remove",
    "secrets_rotate",
    "app_deploy",
    "app_remove",
    "level_create",
    "level_remove",
];
const VAULT_KINDS: &[&str] = &[
    "vault_init",
    "vault_rekey",
    "secrets_rotate",
    "server_join",
    "server_remove",
];
const CERT_KINDS: &[&str] = &["cert_set", "cert_issued", "secrets_rotate", "dns_set"];
const DNS_KINDS: &[&str] = &[
    "dns_set",
    "cert_set",
    "app_deploy",
    "app_remove",
    "server_set_roles",
];

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

pub fn cert_mode_text(m: &Value) -> String {
    match s(m, "mode") {
        "acme_http" => "Let's Encrypt over HTTP".into(),
        "acme_dns" => "Let's Encrypt through DNS".into(),
        "uploaded" => "Uploaded".into(),
        "" => "Not chosen".into(),
        o => fmt::title(&fmt::words(o)),
    }
}

fn dns_mode_text(m: Option<&Value>) -> (String, &'static str) {
    match m.map(|m| s(m, "mode")) {
        Some("provider") => (
            format!(
                "Through {}'s API",
                fmt::title(m.map(|m| s(m, "provider")).unwrap_or(""))
            ),
            "Celliary points names at healthy entry servers and moves them on failover.",
        ),
        Some("own") => (
            "Celliary's own DNS on entry servers".into(),
            "Delegate your zone to the entry servers; they answer with healthy addresses only.",
        ),
        Some("manual") => (
            "Records created by hand".into(),
            "You keep the records below up to date. Failover does not move names by itself.",
        ),
        _ => (
            "Not set".into(),
            "Records are created by hand until you choose a mode.",
        ),
    }
}

#[component]
pub fn SecretsPage() -> impl IntoView {
    let c = ctx();
    let tab = routed_tab(Route::Secrets, "secrets");
    view! {
        <Page
            title="Secrets, certificates and DNS"
            sub="Values live in OpenBao in each cell and never reach the panel. Here you see names, versions, seals, certificates and how names reach the entry servers."
            actions=ViewFn::from(move || view! {
                <button class="btn sm" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::rotate(&st)) }><Icon name="refresh" />"Rotate"</button>
                <button class="btn sm primary" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::secret_set(&st, None)) }><Icon name="plus" />"Secret"</button>
            })
        >
            <Tabs
                label="Secrets, certificates and DNS"
                tabs=vec![("secrets", "Secrets".to_string()), ("vault", "OpenBao".to_string()), ("certs", "Certificates".to_string()), ("dns", "DNS".to_string())]
                active=tab
            />
            {move || match tab.get() {
                "vault" => view! { <VaultView /> }.into_any(),
                "certs" => view! { <CertsView /> }.into_any(),
                "dns" => view! { <DnsTab /> }.into_any(),
                _ => view! { <SecretsView /> }.into_any(),
            }}
        </Page>
    }
}

#[component]
fn SecretsView() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<Vec<SecretMeta>>(|| Some("/secrets".into()), Every::SlowOr(SECRET_KINDS));
    let level = RwSignal::new(String::new());
    let query = RwSignal::new(String::new());
    let levels = Signal::derive(move || {
        let mut v = vec![(String::new(), "All levels".to_string())];
        c.state.with(|s| {
            if let Some(s) = s {
                v.extend(s.levels.values().map(|l| (l.id.clone(), l.name.clone())));
            }
        });
        v
    });
    view! {
        <div class="filters" role="search">
            <div class="field inline grow-field">
                <label for="sec-q" class="sr">"Filter secrets"</label>
                <span class="input-icon"><Icon name="search" /></span>
                <input id="sec-q" type="search" placeholder="Name, application or Podman secret" autocomplete="off" spellcheck="false" prop:value=move || query.get() on:input=move |e| query.set(event_target_value(&e)) />
            </div>
            <Picker id="sec-level" label="Level" value=level opts=levels />
        </div>
        {move || data.with(|l| loaded(l, "This panel cannot reach the secrets duty of its server.", |list| {
            let lv = level.get();
            let q = query.get().to_lowercase();
            let total = list.len();
            let missing = list.iter().filter(|m| !m.present).count();
            let mut groups: BTreeMap<(String, String), Vec<SecretMeta>> = BTreeMap::new();
            for m in list.into_iter().filter(|m| {
                (lv.is_empty() || m.level == lv)
                    && (q.is_empty()
                        || m.name.to_lowercase().contains(&q)
                        || m.app.as_deref().unwrap_or("").contains(&q)
                        || m.podman.as_deref().unwrap_or("").contains(&q))
            }) {
                groups
                    .entry((m.level.clone(), m.app.clone().unwrap_or_default()))
                    .or_default()
                    .push(m);
            }
            if total == 0 {
                return view! {
                    <Empty title="No secrets yet" text="Applications declare the secrets they need in their manifests; Celliary generates them. You can also set one by hand." icon="key">
                        <button class="btn sm primary" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::secret_set(&st, None)) }><Icon name="plus" />"Set a secret"</button>
                    </Empty>
                }.into_any();
            }
            view! {
                {(missing > 0).then(|| view! {
                    <div class="note warn"><Icon name="danger" /><p>{format!("{} declared but not in OpenBao yet. Copies that need {} do not start.", fmt::plural(missing as u64, "secret is", "secrets are"), if missing == 1 { "it" } else { "them" })}</p></div>
                })}
                {groups.is_empty().then(|| view! { <p class="muted">"No secret matches."</p> })}
                {groups.into_iter().map(|((level, app), rows)| {
                    let title = if app.is_empty() { format!("{level} · every application") } else { format!("{app} in {level}") };
                    view! {
                        <section class="card flush">
                            <header class="card-head pad">
                                <Icon name=if app.is_empty() { "layers" } else { "box" } />
                                <h3>{title}</h3>
                                <span class="count">{rows.len()}</span>
                            </header>
                            <div class="table-wrap">
                                <table class="table">
                                    <thead><tr><th>"Name"</th><th>"Version"</th><th>"Source"</th><th>"Changed"</th><th>"Cells"</th><th class="r"><span class="sr">"Actions"</span></th></tr></thead>
                                    <tbody>
                                        {rows.into_iter().map(|m| {
                                            let m2 = m.clone();
                                            let m3 = m.clone();
                                            let drift = matches!((m.version, m.journal_version), (Some(a), Some(b)) if a != b);
                                            let changed = m.set.map(|h| h.wall_ms).or(m.rotated_ms).unwrap_or(0);
                                            view! {
                                                <tr class:warn-row=!m.present>
                                                    <td>
                                                        <span class="mono strong">{m.name.clone()}</span>
                                                        {m.podman.clone().map(|p| view! { <span class="muted small block mono" title="Podman secret">{p}</span> })}
                                                    </td>
                                                    <td class="nowrap">
                                                        {match m.version { Some(v) => view! { <span class="mono">{format!("v{v}")}</span> }.into_any(), None => view! { <span class="muted">"—"</span> }.into_any() }}
                                                        {drift.then(|| view! { <span class="chip t-danger" title="OpenBao and the journal name different versions; servers catch up within a minute.">"syncing"</span> })}
                                                    </td>
                                                    <td>
                                                        {if !m.present {
                                                            view! { <span class="chip t-danger"><Icon name="danger" />"Missing"</span> }.into_any()
                                                        } else {
                                                            match m.source.as_deref() {
                                                                Some("admin") => view! { <span class="chip t-accent"><Icon name="users" />"Set by an admin"</span> }.into_any(),
                                                                Some("generated") => view! { <span class="chip"><Icon name="spark" />"Generated"</span> }.into_any(),
                                                                _ => view! { <span class="muted">"—"</span> }.into_any(),
                                                            }
                                                        }}
                                                        {m.declared.then(|| view! { <span class="chip" title="The application's manifest declares it">"Declared"</span> })}
                                                    </td>
                                                    <td class="muted small nowrap">{move || if changed == 0 { "—".to_string() } else { fmt::ago(changed, c.clock.get()) }}</td>
                                                    <td><span class="chip-row">{m.cells.iter().map(|x| view! { <span class="chip">{x.clone()}</span> }).collect_view()}</span></td>
                                                    <td class="r nowrap">
                                                        <button class="btn sm ghost" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::secret_set(&st, Some(&m2))) }><Icon name="key" />"New value"</button>
                                                        {(m.present || m.journal_version.is_some()).then(|| view! { <button class="icon-btn sm danger-icon" title="Remove" aria-label=format!("Remove secret {}", m.name) on:click=move |_| c.open(acts::secret_remove(&m3))><Icon name="trash" /></button> })}
                                                    </td>
                                                </tr>
                                            }
                                        }).collect_view()}
                                    </tbody>
                                </table>
                            </div>
                        </section>
                    }
                }).collect_view()}
            }.into_any()
        }))}
    }
}

#[component]
fn VaultView() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<VaultStatus>(|| Some("/vault".into()), Every::SlowOr(VAULT_KINDS));
    move || {
        data.with(|l| {
            loaded(l, "This panel cannot reach the secrets duty of its server.", |v| {
                let now = c.clock.get_untracked();
                let inits: BTreeMap<String, VaultInfo> = c.state.with_untracked(|s| {
                    s.as_ref().map(|s| s.vaults.clone()).unwrap_or_default()
                });
                let mut by_cell: BTreeMap<String, Vec<VaultVoter>> = BTreeMap::new();
                for x in &v.voters {
                    by_cell.entry(x.cell.clone()).or_default().push(x.clone());
                }
                for cell in v.cells.iter().chain(inits.keys()) {
                    by_cell.entry(cell.clone()).or_default();
                }
                let me = v.vault.clone().unwrap_or_default();
                let sealed = me.sealed.unwrap_or(false);
                let initialized = me.initialized.unwrap_or(me.initialized_by.is_some());
                let (tone, word) = if !initialized {
                    ("danger", "Not initialised")
                } else if sealed {
                    ("outage", "Sealed")
                } else if me.healthy {
                    ("healthy", "Unsealed")
                } else {
                    ("danger", "Unhealthy")
                };
                let rotations = if v.rotations.is_empty() {
                    c.state.with_untracked(|s| s.as_ref().map(|s| s.rotations.clone()).unwrap_or_default())
                } else {
                    v.rotations.clone()
                };
                view! {
                    {(!v.errors.is_empty()).then(|| view! {
                        <div class="note bad" role="alert"><Icon name="danger" /><div><p class="strong">"The secrets duty reports problems"</p><ul class="plain">{v.errors.iter().map(|e| view! { <li>{e.clone()}</li> }).collect_view()}</ul></div></div>
                    })}
                    <div class="grid-2">
                        <section class="card">
                            <header class="card-head">
                                <Icon name="lock" />
                                <h2>{format!("OpenBao of {}", v.cell)}</h2>
                                <span class="grow"></span>
                                <span class=format!("badge s-{tone}")><Icon name=status_icon(tone) /><span>{word}</span></span>
                            </header>
                            <dl class="kvs">
                                <Kv k="Panel server"><ServerLink id=v.server.clone() /></Kv>
                                <Kv k="Secret store">{if v.store_ready { "Ready" } else { "Not ready: writes wait" }}</Kv>
                                <Kv k="Initialised">{match (&me.initialized_by, me.initialized_at) {
                                    (Some(by), Some(at)) => format!("by {by}, {}", fmt::stamp(at.wall_ms, now)),
                                    (Some(by), None) => format!("by {by}"),
                                    _ => if initialized { "yes".to_string() } else { "not yet".to_string() },
                                }}</Kv>
                                <Kv k="Unseal shares">{if me.holders.is_empty() { "nobody".to_string() } else { me.holders.join(", ") }}</Kv>
                            </dl>
                            {(!me.detail.is_empty()).then(|| view! { <p class="muted small">{me.detail.clone()}</p> })}
                        </section>
                        <section class="card">
                            <header class="card-head">
                                <Icon name="clock" />
                                <h2>"Rotation"</h2>
                                <span class="grow"></span>
                                <button class="btn sm" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::rotate(&st)) }><Icon name="refresh" />"Rotate now"</button>
                            </header>
                            {v.rotation_days.clone().map(|d| view! {
                                <dl class="kvs">
                                    <Kv k="Internal certificates">{format!("every {} days", d.certificates)}</Kv>
                                    <Kv k="Generated passwords">{format!("every {} days", d.passwords)}</Kv>
                                </dl>
                            })}
                            {if rotations.is_empty() {
                                view! { <p class="muted">"Never rotated by hand."</p> }.into_any()
                            } else {
                                view! {
                                    <ul class="rows dense">
                                        {rotations.into_iter().rev().take(6).map(|r| view! {
                                            <li class="row">
                                                <span class="muted small nowrap">{fmt::stamp(r.at.wall_ms, now)}</span>
                                                <span class="strong">{fmt::title(&r.scope.label())}</span>
                                                <span class="muted ellipsis">{r.reason.clone()}</span>
                                            </li>
                                        }).collect_view()}
                                    </ul>
                                }.into_any()
                            }}
                        </section>
                    </div>
                    <h2 class="group-title">"OpenBao per cell" <span class="count">{by_cell.len()}</span></h2>
                    {by_cell.is_empty().then(|| view! { <p class="muted">"No voter reports OpenBao yet."</p> })}
                    <div class="vault-grid">
                        {by_cell.into_iter().map(|(cell, voters)| {
                            let init = inits.get(&cell).cloned();
                            let reported = !voters.is_empty();
                            let bad = voters.iter().filter(|x| !x.healthy).count();
                            let sealed_n = voters.iter().filter(|x| x.detail.to_lowercase().contains("sealed") && !x.detail.to_lowercase().contains("unsealed")).count();
                            let (tone, word) = if !reported {
                                ("unknown", "No reports here".to_string())
                            } else if sealed_n > 0 {
                                ("outage", format!("{sealed_n} sealed"))
                            } else if bad > 0 {
                                ("danger", format!("{bad} unhealthy"))
                            } else {
                                ("healthy", "All unsealed".to_string())
                            };
                            view! {
                                <section class=format!("card vault-cell s-{tone}")>
                                    <header class="card-head">
                                        <span class=format!("dot s-{tone}")></span>
                                        <h3><CellLink id=cell.clone() /></h3>
                                        <span class="grow"></span>
                                        <span class=format!("chip t-{}", match tone { "healthy" => "good", "outage" => "outage", "danger" => "danger", _ => "" })>{word}</span>
                                    </header>
                                    {if voters.is_empty() && cell != v.cell {
                                        view! { <RemoteVault cell=cell.clone() /> }.into_any()
                                    } else if voters.is_empty() {
                                        view! { <p class="muted small">"No voter of this cell reports OpenBao yet."</p> }.into_any()
                                    } else {
                                        view! {
                                            <ul class="rows dense">
                                                {voters.into_iter().map(|x| view! {
                                                    <li class="row">
                                                        {health_dot(x.healthy, if x.healthy { "healthy" } else { "unhealthy" })}
                                                        <ServerLink id=x.server.clone() />
                                                        <span class="muted small ellipsis grow">{x.detail.clone()}</span>
                                                        <span class="muted small nowrap">{fmt::ago(x.at_ms, now)}</span>
                                                    </li>
                                                }).collect_view()}
                                            </ul>
                                        }.into_any()
                                    }}
                                    {init.map(|i| view! {
                                        <p class="muted small">{format!("Initialised by {} {} · {} hold sealed unseal shares", i.by, fmt::ago(i.at.wall_ms, now), fmt::plural(i.sealed.len() as u64, "server", "servers"))}</p>
                                    })}
                                </section>
                            }
                        }).collect_view()}
                    </div>
                }
                .into_any()
            })
        })
    }
}

#[component]
fn RemoteVault(cell: String) -> impl IntoView {
    let c = ctx();
    let path = format!("/vault?cell={}", crate::api::q(&cell));
    let data = fetch_on::<VaultStatus>(move || Some(path.clone()), Every::SlowOr(VAULT_KINDS));
    move || {
        data.with(|l| {
            loaded(l, "No voter of this cell answered the panel.", |v| {
                let now = c.clock.get_untracked();
                let me = v.vault.clone().unwrap_or_default();
                let word = if me.sealed == Some(true) {
                    "Sealed"
                } else if me.healthy {
                    "Unsealed"
                } else {
                    "Unhealthy"
                };
                view! {
                    <p class="small">
                        <span class="strong">{word}</span>
                        {format!(" according to {}", v.server)}
                        {(!me.detail.is_empty()).then(|| format!(": {}", me.detail))}
                    </p>
                    <ul class="rows dense">
                        {v.voters.into_iter().map(|x| view! {
                            <li class="row">
                                {health_dot(x.healthy, if x.healthy { "healthy" } else { "unhealthy" })}
                                <ServerLink id=x.server.clone() />
                                <span class="muted small ellipsis grow">{x.detail.clone()}</span>
                                <span class="muted small nowrap">{fmt::ago(x.at_ms, now)}</span>
                            </li>
                        }).collect_view()}
                    </ul>
                }
                .into_any()
            })
        })
    }
}

fn expiry_tone(days: i64) -> &'static str {
    if days < 7 {
        "outage"
    } else if days < 21 {
        "danger"
    } else {
        "healthy"
    }
}

#[component]
fn CertsView() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<Vec<CertView>>(|| Some("/certs".into()), Every::SlowOr(CERT_KINDS));
    view! {
        <div class="filters">
            <p class="muted small grow">"Public certificates of your domains. Let's Encrypt certificates renew by themselves 30 days before they expire."</p>
            <button class="btn sm" on:click=move |_| c.open(acts::cert_set(None, None))><Icon name="plus" />"Certificate"</button>
        </div>
        {move || data.with(|l| loaded(l, "This panel cannot reach the secrets duty of its server.", |mut list| {
            if list.is_empty() {
                return view! {
                    <Empty title="No certificates" text="Entry servers request one for every public domain on first use." icon="lock">
                        <button class="btn sm" on:click=move |_| c.open(acts::cert_set(None, None))><Icon name="plus" />"Add a certificate"</button>
                    </Empty>
                }.into_any();
            }
            list.sort_by_key(|x| x.days_left.unwrap_or(i64::MAX));
            let now = c.clock.get_untracked();
            view! {
                <div class="cert-list">
                    {list.into_iter().map(|x| {
                        let mode = x.mode.clone().unwrap_or(Value::Null);
                        let mode_key = s(&mode, "mode").to_string();
                        let acme = mode_key.starts_with("acme");
                        let days = x.days_left;
                        let tone = days.map(expiry_tone).unwrap_or("unknown");
                        let pct = days.map(|d| d.clamp(0, 90) as f64 / 90.0 * 100.0).unwrap_or(0.0);
                        let (d1, d2) = (x.domain.clone(), x.domain.clone());
                        let mk = mode_key.clone();
                        view! {
                            <article class=format!("card cert s-{tone}")>
                                <header class="card-head">
                                    <Icon name="lock" />
                                    <h3 class="mono">{x.domain.clone()}</h3>
                                    <span class="chip">{cert_mode_text(&mode)}</span>
                                    {(!x.configured).then(|| view! { <span class="chip t-danger" title="No certificate mode is stored for this domain yet">"Not configured"</span> })}
                                    <span class="grow"></span>
                                    {acme.then(|| view! { <button class="btn sm ghost" on:click=move |_| c.open(acts::cert_renew(&d1))><Icon name="refresh" />"Renew"</button> })}
                                    <button class="btn sm ghost" on:click=move |_| c.open(acts::cert_set(Some(&d2), Some(&mk)))><Icon name="edit" />"Change"</button>
                                </header>
                                <div class="cert-body">
                                    <div class="expiry">
                                        <span class="expiry-days num">{match days { Some(d) if d < 0 => "Expired".to_string(), Some(d) => fmt::plural(d as u64, "day", "days"), None => "—".into() }}</span>
                                        <span class=format!("expiry-bar t-{}", match tone { "healthy" => "ok", "danger" => "warn", _ => "bad" }) role="meter" aria-label="Days left" aria-valuemin="0" aria-valuemax="90" aria-valuenow=days.unwrap_or(0).to_string()>
                                            <span style:width=format!("{pct:.0}%")></span>
                                        </span>
                                        <span class="muted small">{x.not_after_ms.map(|t| format!("until {}", fmt::stamp(t, now))).unwrap_or_else(|| "not issued yet".into())}</span>
                                    </div>
                                    <dl class="kvs">
                                        <Kv k="Issuer">{x.issuer.clone().unwrap_or_else(|| "—".into())}</Kv>
                                        <Kv k="Issued by">{x.issued_by.clone().map(|i| view! { <ServerLink id=i /> }.into_any()).unwrap_or_else(|| "—".into_any())}</Kv>
                                        <Kv k="Fingerprint"><span class="mono small" title=x.fingerprint.clone().unwrap_or_default()>{x.fingerprint.clone().map(|f| fmt::short(&f, 23)).unwrap_or_else(|| "—".into())}</span></Kv>
                                        <Kv k="Cells"><span class="chip-row">{x.cells.iter().map(|cl| view! { <span class="chip">{cl.clone()}</span> }).collect_view()}</span></Kv>
                                    </dl>
                                </div>
                                {x.last_error.clone().map(|e| view! { <div class="note bad"><Icon name="danger" /><p>"Last attempt failed: " {e}</p></div> })}
                            </article>
                        }
                    }).collect_view()}
                </div>
            }.into_any()
        }))}
    }
}

#[component]
fn DnsTab() -> impl IntoView {
    let c = ctx();
    let mode = fetch_on::<DnsView>(|| Some("/dns".into()), Every::SlowOr(DNS_KINDS));
    let records = fetch_on::<DnsRecords>(|| Some("/dns/records".into()), Every::SlowOr(DNS_KINDS));
    view! {
        {move || mode.with(|l| loaded(l, "This panel cannot reach the secrets duty of its server.", |d| {
            let (text, explain) = dns_mode_text(d.mode.as_ref());
            let cur = d.mode.clone();
            view! {
                <div class="grid-2">
                    <section class="card">
                        <header class="card-head">
                            <Icon name="globe" />
                            <h2>"DNS mode"</h2>
                            <span class="grow"></span>
                            <button class="btn sm" on:click=move |_| c.open(acts::dns_set(cur.as_ref()))><Icon name="edit" />"Change"</button>
                        </header>
                        <p class="strong">{text}</p>
                        <p class="muted small">{explain}</p>
                        {d.mode.as_ref().filter(|m| s(m, "mode") == "provider").map(|m| view! {
                            <p class="muted small"><Icon name="key" />" The API token is kept in " <span class="mono">{s(m, "secret_ref").to_string()}</span> " and never shown."</p>
                        })}
                    </section>
                    <section class="card">
                        <header class="card-head">
                            <Icon name="server" />
                            <h2>"Servers keeping DNS"</h2>
                            <span class="count">{d.servers.len()}</span>
                        </header>
                        {if d.servers.is_empty() {
                            view! { <p class="muted">"No server reports DNS work."</p> }.into_any()
                        } else {
                            view! {
                                <ul class="rows dense">
                                    {d.servers.iter().map(|x| view! {
                                        <li class="row">
                                            {health_dot(x.healthy, if x.healthy { "healthy" } else { "unhealthy" })}
                                            <ServerLink id=x.server.clone() />
                                            <span class="chip">{fmt::title(&fmt::words(&x.role))}</span>
                                            <span class="muted small ellipsis">{x.detail.clone()}</span>
                                        </li>
                                    }).collect_view()}
                                </ul>
                            }.into_any()
                        }}
                    </section>
                </div>
            }.into_any()
        }))}
        {move || records.with(|l| loaded(l, "This panel cannot list DNS records.", |r| {
            view! {
                {(!r.missing.is_empty()).then(|| view! {
                    <div class="note bad"><Icon name="danger" /><p>"No entry server can answer for " <span class="mono">{r.missing.join(", ")}</span> ". Users of these domains get no address."</p></div>
                })}
                {(!r.left_out.is_empty()).then(|| view! {
                    <div class="note warn"><Icon name="danger" /><p>"Left out of the records until they report again: " <span class="mono">{r.left_out.join(", ")}</span></p></div>
                })}
                <section class="card flush">
                    <header class="card-head pad">
                        <Icon name="journal" />
                        <h2>"Records"</h2>
                        <span class="count">{r.records.len()}</span>
                        <span class="grow"></span>
                        <span class="muted small">{if r.mode.as_ref().map(|m| s(m, "mode")) == Some("manual") { "Create these by hand at your DNS host." } else { "Celliary keeps these up to date." }}</span>
                    </header>
                    {if r.records.is_empty() {
                        view! { <p class="muted pad">"No public domain needs a record yet."</p> }.into_any()
                    } else {
                        view! {
                            <div class="table-wrap">
                                <table class="table compact">
                                    <thead><tr><th>"Name"</th><th>"Type"</th><th>"Content"</th><th class="r">"TTL"</th></tr></thead>
                                    <tbody>
                                        {r.records.iter().map(|x| view! {
                                            <tr><td class="mono">{x.name.clone()}</td><td><span class="chip">{x.kind.clone()}</span></td><td class="mono">{x.content.clone()}</td><td class="r num">{format!("{} s", x.ttl)}</td></tr>
                                        }).collect_view()}
                                    </tbody>
                                </table>
                            </div>
                        }.into_any()
                    }}
                </section>
            }.into_any()
        }))}
    }
}
