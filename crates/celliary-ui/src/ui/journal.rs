use crate::api;
use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::kit::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::Value;

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn money_of(v: Option<&Value>) -> Option<String> {
    let m: Money = serde_json::from_value(v?.clone()).ok()?;
    (!m.currency.is_empty()).then(|| fmt::money(&m))
}

fn scope_of(v: Option<&Value>) -> String {
    v.and_then(|x| serde_json::from_value::<Scope>(x.clone()).ok())
        .map(|x| x.label())
        .unwrap_or_else(|| "whole comb".into())
}

pub fn describe(a: &Value) -> String {
    let t = s(a, "type");
    match t {
        "server_join" => format!(
            "{} joined {} at {}",
            s(a, "server"),
            s(a, "cell"),
            s(a, "site")
        ),
        "server_quarantine" => format!("Quarantined {}: {}", s(a, "server"), s(a, "reason")),
        "server_release" => format!("Released {}", s(a, "server")),
        "server_set_roles" => format!(
            "Roles of {}: {}",
            s(a, "server"),
            a.get("roles")
                .and_then(Value::as_array)
                .map(|r| r
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "))
                .unwrap_or_default()
        ),
        "server_set_price" => match money_of(a.get("price")) {
            Some(m) => format!("Price of {}: {m} per month", s(a, "server")),
            None => format!("Price of {} removed", s(a, "server")),
        },
        "server_remove" => format!("Removed {}", s(a, "server")),
        "server_dead" => format!("{} declared dead", s(a, "server")),
        "cell_create" => format!("Cell {} created", s(a, "cell")),
        "cell_quarantine" => format!("Quarantined cell {}: {}", s(a, "cell"), s(a, "reason")),
        "cell_release" => format!("Released cell {}", s(a, "cell")),
        "cell_set_guardians" => {
            let g = a
                .get("guardians")
                .and_then(Value::as_array)
                .map(|g| {
                    g.iter()
                        .map(|x| format!("{} ({})", s(x, "cell"), s(x, "mode")))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            format!(
                "Guardians of {}: {}",
                s(a, "cell"),
                if g.is_empty() { "none".into() } else { g }
            )
        }
        "cell_set_spare_rule" => format!(
            "Spare rule of {}: {} per site",
            s(a, "cell"),
            a.get("spares_per_site")
                .map(|v| v.to_string())
                .unwrap_or_default()
        ),
        "guardian_takeover" => format!("{} took over {}", s(a, "guardian"), s(a, "cell")),
        "guardian_return" => format!("{} returned to its own servers", s(a, "cell")),
        "level_create" => format!("Level {} created", s(a, "level")),
        "level_remove" => format!("Level {} removed", s(a, "level")),
        "app_deploy" => format!(
            "{} {} deployed in {}",
            s(a, "app"),
            s(a, "version"),
            s(a, "level")
        ),
        "app_remove" => format!("{} removed from {}", s(a, "app"), s(a, "level")),
        "release_start" => format!(
            "Release of {} {} in {}",
            s(a, "app"),
            s(a, "version"),
            s(a, "level")
        ),
        "release_progress" => {
            let st: ReleaseState = a
                .get("state")
                .cloned()
                .and_then(|x| serde_json::from_value(x).ok())
                .unwrap_or_default();
            format!(
                "{}: {}",
                s(a, "release"),
                crate::ui::releases::state_text(&st)
            )
        }
        "scale_set" => format!(
            "{}/{}/{} in {}: {} copies",
            s(a, "level"),
            s(a, "app"),
            s(a, "component"),
            s(a, "cell"),
            a.get("replicas").map(|v| v.to_string()).unwrap_or_default()
        ),
        "port_open" => {
            let r = a.get("rule").cloned().unwrap_or(Value::Null);
            let target: PortTarget = r
                .get("target")
                .cloned()
                .and_then(|x| serde_json::from_value(x).ok())
                .unwrap_or_default();
            format!(
                "Opened {}/{} on {}",
                r.get("port").map(|v| v.to_string()).unwrap_or_default(),
                s(&r, "proto"),
                crate::ui::parts::target_label(&target)
            )
        }
        "port_close" => format!("Closed port rule {}", s(a, "rule")),
        "admin_grant" => format!(
            "{} granted {} on {}",
            s(a, "admin"),
            s(a, "role"),
            scope_of(a.get("scope"))
        ),
        "admin_revoke" => format!("{} revoked", s(a, "admin")),
        "cost_set" => {
            let i = a.get("item").cloned().unwrap_or(Value::Null);
            format!(
                "Cost {}: {} per month",
                s(&i, "name"),
                money_of(i.get("monthly")).unwrap_or_default()
            )
        }
        "cost_remove" => format!("Cost item {} removed", s(a, "item")),
        "dns_set" => format!(
            "DNS mode: {}",
            a.get("mode")
                .map(|m| fmt::words(s(m, "mode")))
                .unwrap_or_default()
        ),
        "cert_set" => format!("Certificate for {}", s(a, "domain")),
        "secrets_rotate" => format!(
            "Secrets rotated for {}: {}",
            scope_of(a.get("scope")),
            s(a, "reason")
        ),
        "alert_raise" => format!("Alert: {}", s(a, "text")),
        "alert_resolve" => format!("Alert {} resolved", s(a, "alert")),
        "drill_schedule" => format!(
            "Drill scheduled: {}",
            a.get("kind")
                .map(|k| fmt::words(s(k, "kind")))
                .unwrap_or_default()
        ),
        "drill_update" => format!(
            "Drill {}: {}",
            s(a, "drill"),
            a.get("state")
                .map(|k| fmt::words(s(k, "state")))
                .unwrap_or_default()
        ),
        "drill_notice" => format!(
            "Drill {}: {} via {} {}",
            s(a, "drill"),
            fmt::words(s(a, "event")),
            s(a, "channel"),
            if a.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                "sent"
            } else {
                "failed"
            }
        ),
        "s3_keys_set" => format!("S3 keys {} stored at {}", s(a, "name"), s(a, "secret_ref")),
        "bucket_handback" => format!(
            "Bucket {} of {}: {} objects written on guardian {} copied back",
            s(a, "bucket"),
            s(a, "cell"),
            a.get("objects").and_then(Value::as_u64).unwrap_or(0),
            s(a, "guardian")
        ),
        "channel_tested" => format!(
            "Test message via {} {}",
            s(a, "channel"),
            if a.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                "sent"
            } else {
                "failed"
            }
        ),
        "note" => format!("Note: {}", s(a, "text")),
        "comb_init" => format!("Comb {} created", s(a, "name")),
        "root_threshold_set" => match a.get("threshold").filter(|v| !v.is_null()) {
            Some(th) => format!(
                "Root signing needs {} admins",
                th.get("k")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "several".into())
            ),
            None => "Root signing set to the single root key".into(),
        },
        "cell_set_s3" => format!("Object storage of {} changed", s(a, "cell")),
        "site_create" => format!("Site {} added to {}", s(a, "site"), s(a, "cell")),
        "admin_credentials" => {
            let has = |k: &str| a.get(k).is_some_and(|v| !v.is_null());
            let set: Vec<&str> = [
                ("public_key", "key"),
                ("password_phc", "password"),
                ("totp_sealed", "one-time codes"),
            ]
            .into_iter()
            .filter(|(k, _)| has(k))
            .map(|(_, label)| label)
            .collect();
            format!(
                "Sign-in of {}: {}",
                s(a, "admin"),
                if set.is_empty() {
                    "removed".into()
                } else {
                    set.join(", ")
                }
            )
        }
        "unit_home_set" => format!(
            "{} {} now lives in {}",
            s(a, "kind"),
            s(a, "unit"),
            s(a, "cell")
        ),
        "name_claim" => format!(
            "Name {} taken by {} in {}",
            s(a, "name"),
            s(a, "unit"),
            s(a, "cell")
        ),
        "setting_set" => format!("Setting {} changed", s(a, "key")),
        "ziti_enrolled" => format!("{} enrolled in OpenZiti", s(a, "server")),
        "wg_key_set" => format!("{} published its WireGuard key", s(a, "server")),
        "overlay_ready" => format!(
            "{} now talks to other servers over OpenZiti",
            s(a, "server")
        ),
        "tunnel_set" => {
            let classes: Vec<&str> = a
                .get("classes")
                .and_then(Value::as_array)
                .map(|c| c.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            if classes.is_empty() {
                format!("Fast tunnel {} – {} removed", s(a, "a"), s(a, "b"))
            } else {
                format!(
                    "Fast tunnel {} – {}: {}",
                    s(a, "a"),
                    s(a, "b"),
                    classes.join(", ")
                )
            }
        }
        "vault_init" => format!("OpenBao of {} initialised", s(a, "cell")),
        "vault_rekey" => format!(
            "OpenBao unseal shares of {} dealt to its voters again",
            s(a, "cell")
        ),
        "secret_set" => format!(
            "Secret {} of {}{} set (version {})",
            s(a, "name"),
            s(a, "level"),
            a.get("app")
                .and_then(Value::as_str)
                .map(|x| format!("/{x}"))
                .unwrap_or_default(),
            a.get("version").map(|v| v.to_string()).unwrap_or_default()
        ),
        "secret_remove" => format!(
            "Secret {} of {}{} removed",
            s(a, "name"),
            s(a, "level"),
            a.get("app")
                .and_then(Value::as_str)
                .map(|x| format!("/{x}"))
                .unwrap_or_default()
        ),
        "cert_issued" => format!(
            "Certificate for {} issued by {}",
            s(a, "domain"),
            s(a, "issuer")
        ),
        "backup_done" => {
            let ok = a.get("ok").and_then(Value::as_bool).unwrap_or(false);
            format!(
                "{} backup of {} in {} to {}: {}",
                fmt::title(s(a, "kind")),
                s(a, "service"),
                s(a, "cell"),
                s(a, "repo"),
                if ok { "done" } else { "failed" }
            )
        }
        "restore_checked" => {
            let ok = a.get("ok").and_then(Value::as_bool).unwrap_or(false);
            format!(
                "Restore check of {} in {} from {}: {}",
                s(a, "service"),
                s(a, "cell"),
                s(a, "repo"),
                if ok { "passed" } else { "failed" }
            )
        }
        "alert_ack" => format!("Alert {} acknowledged", s(a, "alert")),
        "alert_sent" => {
            let ok = a.get("ok").and_then(Value::as_bool).unwrap_or(false);
            format!(
                "Alert {} {} channel {}",
                s(a, "alert"),
                if ok { "sent to" } else { "not delivered to" },
                s(a, "channel")
            )
        }
        "alert_channel_set" => {
            let c = a.get("channel").cloned().unwrap_or(Value::Null);
            format!(
                "Alert channel {} ({})",
                s(&c, "name"),
                fmt::words(s(&c, "kind"))
            )
        }
        "alert_channel_remove" => format!("Alert channel {} removed", s(a, "channel")),
        "on_duty_set" => format!(
            "On-duty schedule: {} shift(s)",
            a.get("shifts")
                .and_then(Value::as_array)
                .map(|x| x.len())
                .unwrap_or(0)
        ),
        "upgrade_start" => format!("Upgrade of Celliary to {}", s(a, "version")),
        "upgrade_progress" => {
            let st: ReleaseState = a
                .get("state")
                .cloned()
                .and_then(|x| serde_json::from_value(x).ok())
                .unwrap_or_default();
            format!(
                "Upgrade {}: {}",
                s(a, "upgrade"),
                crate::ui::releases::state_text(&st)
            )
        }
        "admin_passkey_add" => format!("Passkey {} added for {}", s(a, "label"), s(a, "admin")),
        "admin_passkey_remove" => format!("A passkey of {} removed", s(a, "admin")),
        "name_release" => format!("Name {} released", s(a, "name")),
        _ => fmt::title(&fmt::words(t)),
    }
}

const KINDS: &[&str] = &[
    "comb_init",
    "root_threshold_set",
    "cell_create",
    "site_create",
    "server_join",
    "server_quarantine",
    "server_release",
    "server_set_roles",
    "server_set_price",
    "server_remove",
    "server_dead",
    "cell_quarantine",
    "cell_release",
    "cell_set_guardians",
    "cell_set_spare_rule",
    "cell_set_s3",
    "guardian_takeover",
    "level_create",
    "level_remove",
    "app_deploy",
    "app_remove",
    "release_start",
    "release_progress",
    "scale_set",
    "port_open",
    "port_close",
    "admin_grant",
    "admin_revoke",
    "admin_credentials",
    "cost_set",
    "cost_remove",
    "dns_set",
    "cert_set",
    "secrets_rotate",
    "alert_raise",
    "alert_resolve",
    "drill_schedule",
    "drill_update",
    "drill_notice",
    "channel_tested",
    "bucket_handback",
    "s3_keys_set",
    "ziti_enrolled",
    "wg_key_set",
    "overlay_ready",
    "tunnel_set",
    "vault_init",
    "vault_rekey",
    "secret_set",
    "secret_remove",
    "cert_issued",
    "backup_done",
    "restore_checked",
    "guardian_return",
    "alert_ack",
    "alert_sent",
    "alert_channel_set",
    "alert_channel_remove",
    "on_duty_set",
    "upgrade_start",
    "upgrade_progress",
    "admin_passkey_add",
    "admin_passkey_remove",
    "unit_home_set",
    "name_claim",
    "name_release",
    "setting_set",
    "note",
];

#[component]
pub fn JournalPage(conflicts: bool) -> impl IntoView {
    let c = ctx();
    let tab = RwSignal::new(if conflicts { "conflicts" } else { "log" });
    Effect::new(move |_| {
        let r = if tab.get() == "conflicts" {
            Route::Conflicts
        } else {
            Route::Journal
        };
        if c.route.get_untracked() != r {
            c.go(r);
        }
    });
    let count = Memo::new(move |_| {
        c.overview
            .with(|o| o.as_ref().map(|o| o.journal.conflicts).unwrap_or(0))
    });
    view! {
        <Page title="Audit log" sub="Every change, who made it and whether a second site has it.">
            {move || view! {
                <crate::ui::parts::Tabs
                    label="Audit views"
                    tabs=vec![("log", "Changes".to_string()), ("conflicts", format!("Conflicts and rejections ({})", count.get()))]
                    active=tab
                />
            }}
            {move || if tab.get() == "conflicts" { view! { <Conflicts /> }.into_any() } else { view! { <Log /> }.into_any() }}
        </Page>
    }
}

#[component]
fn Log() -> impl IntoView {
    let c = ctx();
    let kind = RwSignal::new(String::new());
    let cell = RwSignal::new(String::new());
    let author = RwSignal::new(String::new());
    let base = Memo::new(move |_| {
        let mut p = "/journal?limit=50".to_string();
        for (k, v) in [
            ("kind", kind.get()),
            ("cell", cell.get()),
            ("author", author.get()),
        ] {
            if !v.is_empty() {
                p.push_str(&format!("&{k}={}", api::q(&v)));
            }
        }
        p
    });
    let first = fetch_on::<JournalPage>(move || Some(base.get()), Every::Version);
    let more: RwSignal<Vec<JournalRow>> = RwSignal::new(Vec::new());
    let next: RwSignal<Option<String>> = RwSignal::new(None);
    let more_busy = RwSignal::new(false);
    let more_err: RwSignal<Option<String>> = RwSignal::new(None);
    Effect::new(move |_| {
        base.track();
        more.set(Vec::new());
        next.set(None);
    });
    let cursor = Memo::new(move |_| {
        if more.with(|m| m.is_empty()) {
            first.with(|f| f.data.as_ref().and_then(|d| d.next.clone()))
        } else {
            next.get()
        }
    });
    let load_more = move |_| {
        let Some(cur) = cursor.get_untracked() else {
            return;
        };
        more_busy.set(true);
        more_err.set(None);
        let path = format!("{}&before={}", base.get_untracked(), api::q(&cur));
        spawn_local(async move {
            match api::get::<JournalPage>(&path).await {
                Ok(p) => {
                    more.update(|m| m.extend(p.entries));
                    next.set(p.next);
                }
                Err(e) => more_err.set(Some(e.text())),
            }
            more_busy.set(false);
        });
    };
    let rows = Memo::new(move |_| {
        let mut list = first.with(|f| {
            f.data
                .as_ref()
                .map(|d| d.entries.clone())
                .unwrap_or_default()
        });
        let seen: std::collections::BTreeSet<EntryId> =
            list.iter().map(|r| r.entry.id.clone()).collect();
        list.extend(
            more.get()
                .into_iter()
                .filter(|r| !seen.contains(&r.entry.id)),
        );
        list
    });
    let cells = Memo::new(move |_| {
        c.overview.with(|o| {
            o.as_ref()
                .map(|o| o.cells.iter().map(|x| x.id.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let admins = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .map(|s| s.admins.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    let pending = Memo::new(move |_| {
        c.overview
            .with(|o| o.as_ref().map(|o| o.journal.uncommitted).unwrap_or(0))
    });
    let sel = |id: &'static str,
               label: &'static str,
               all: &'static str,
               sig: RwSignal<String>,
               opts: Signal<Vec<String>>,
               words: bool| {
        view! {
            <div class="field inline">
                <label for=id>{label}</label>
                <select id=id prop:value=move || sig.get() on:change=move |e| sig.set(event_target_value(&e))>
                    <option value="">{all}</option>
                    {move || opts.get().into_iter().map(|v| {
                        let l = if words { fmt::title(&fmt::words(&v)) } else { v.clone() };
                        view! { <option value=v.clone() selected=sig.get_untracked() == v>{l}</option> }
                    }).collect_view()}
                </select>
            </div>
        }
    };
    view! {
        <div class="filters">
            {sel("j-kind", "Kind", "All kinds", kind, Signal::derive(|| KINDS.iter().map(|k| k.to_string()).collect()), true)}
            {sel("j-cell", "Cell", "All cells", cell, cells.into(), false)}
            {sel("j-author", "Admin", "Anyone", author, admins.into(), false)}
            <span class="grow"></span>
            {move || (pending.get() > 0).then(|| view! { <span class="chip t-danger"><Icon name="clock" />{fmt::plural(pending.get(), "change waits", "changes wait")}" for a second site"</span> })}
            <button class="btn sm" on:click=move |_| c.open(crate::ui::acts::note())><Icon name="edit" />"Note"</button>
        </div>
        {move || first.with(|f| f.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
        {move || {
            if first.with(|f| f.busy && f.data.is_none()) {
                return view! { <Skeleton lines=10 /> }.into_any();
            }
            if rows.with(|r| r.is_empty()) {
                return view! { <Empty title="No entries match" text="Clear a filter to see more." icon="journal" /> }.into_any();
            }
            view! {
                <ol class="journal">
                    <For each=move || rows.get() key=|r| (r.entry.id.clone(), r.committed, r.rejected.clone()) let:r>
                        <JournalLine r=r />
                    </For>
                </ol>
            }.into_any()
        }}
        {move || more_err.get().map(|e| view! { <div class="inline-error" role="alert"><Icon name="danger" /><p>{e}</p></div> })}
        <Show when=move || cursor.get().is_some()>
            <div class="load-more">
                <button class="btn" disabled=move || more_busy.get() on:click=load_more>{move || if more_busy.get() { "Loading…" } else { "Load older entries" }}</button>
            </div>
        </Show>
    }
}

#[component]
fn JournalLine(r: JournalRow) -> impl IntoView {
    let c = ctx();
    let open = RwSignal::new(false);
    let e = r.entry.clone();
    let kind = s(&e.action, "type").to_string();
    let (state_cls, state_icon, state_text) = match (&r.rejected, r.committed) {
        (Some(_), _) => ("outage", "x", "Rejected".to_string()),
        (None, true) => ("healthy", "check", "Committed".to_string()),
        (None, false) => ("danger", "clock", "Waiting for a second site".to_string()),
    };
    let raw = serde_json::to_string_pretty(&e).unwrap_or_default();
    let wall = e.hlc.wall_ms;
    view! {
        <li class=format!("jline k-{}", kind.split('_').next().unwrap_or(""))>
            <button class="jline-main" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                <span class="j-time mono small" title=fmt::stamp(wall, c.clock.get_untracked())>{move || fmt::stamp(wall, c.clock.get())}</span>
                <span class="j-text">
                    <span class="j-desc">{describe(&e.action)}</span>
                    <span class="muted small">
                        {e.author.label()}
                        {e.cell.clone().map(|cl| format!(" · {cl}"))}
                        " · "
                        <span class="mono">{e.id.label()}</span>
                    </span>
                </span>
                {e.split_confirmed.then(|| view! { <span class="chip t-danger" title="Confirmed during a split"><Icon name="split" />"split"</span> })}
                <span class=format!("badge quiet s-{state_cls}")><Icon name=state_icon /><span>{state_text}</span></span>
            </button>
            {r.rejected.clone().map(|why| view! { <p class="j-reject bad-text small"><Icon name="info" />{why}</p> })}
            <Show when=move || open.get()>
                <pre class="raw">{raw.clone()}</pre>
            </Show>
        </li>
    }
}

#[component]
fn Conflicts() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<Vec<Conflict>>(|| Some("/conflicts".into()), Every::Version);
    let rejected = Memo::new(move |_| {
        c.state
            .with(|s| s.as_ref().map(|s| s.rejected.clone()).unwrap_or_default())
    });
    view! {
        <p class="muted">"When both sides of a split change the same thing, the later change by the comb's clock wins. The other one is listed here; repeat it if it still matters."</p>
        {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
        {move || {
            if data.with(|d| d.busy && d.data.is_none()) {
                return view! { <Skeleton lines=4 /> }.into_any();
            }
            let list = data.with(|d| d.data.clone().unwrap_or_default());
            if list.is_empty() {
                return view! { <Empty title="No conflicts" text="Every change merged cleanly." icon="check" /> }.into_any();
            }
            view! {
                <ul class="rows conflicts">
                    {list.into_iter().rev().map(|k| view! {
                        <li class="row conflict">
                            <Icon name="conflict" />
                            <div class="grow">
                                <p><span class="mono strong">{k.key.clone()}</span></p>
                                <p class="small">
                                    <span class="ok-text"><Icon name="check" />"kept "</span>
                                    {fmt::words(&k.winner_kind)}" "<span class="mono muted">{k.winner.label()}</span>
                                    " · "
                                    <span class="bad-text"><Icon name="x" />"dropped "</span>
                                    {fmt::words(&k.loser_kind)}" "<span class="mono muted">{k.loser.label()}</span>
                                </p>
                            </div>
                            <span class="muted small">{fmt::stamp(k.at.wall_ms, c.clock.get_untracked())}</span>
                        </li>
                    }).collect_view()}
                </ul>
            }.into_any()
        }}
        <h2 class="group-title">"Rejected changes" <span class="count">{move || rejected.with(|r| r.len())}</span></h2>
        {move || {
            let list = rejected.get();
            if list.is_empty() {
                return view! { <p class="muted">"No change was rejected."</p> }.into_any();
            }
            view! {
                <ul class="rows">
                    {list.into_iter().map(|r| view! {
                        <li class="row">
                            <Icon name="x" class="t-outage" />
                            <span class="strong">{fmt::title(&fmt::words(&r.kind))}</span>
                            <span class="mono muted small">{r.id.label()}</span>
                            <span class="grow"></span>
                            <span class="small">{r.reason.clone()}</span>
                        </li>
                    }).collect_view()}
                </ul>
            }.into_any()
        }}
    }
}
