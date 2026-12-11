use crate::api::{self, PasskeyList, PasskeySummary};
use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;

fn kind_label(k: Option<&str>) -> &'static str {
    match k {
        Some("hardware_key") => "Hardware key",
        Some("passkey") => "Passkey",
        _ => "Unknown kind",
    }
}

fn remove_spec(admin: &str, key: &PasskeySummary, you: bool) -> ActionSpec {
    let spec = ActionSpec::fixed(
        &format!("Remove {}", key.label),
        "Remove key",
        true,
        json!({ "type": "admin_passkey_remove", "admin": admin, "credential": key.credential }),
    );
    if you {
        spec.intro("You can no longer sign in with this key. Sessions you have now stay open.")
    } else {
        spec.intro(format!(
            "{admin} can no longer sign in with this key. Their open sessions stay open; revoke the admin to end them."
        ))
    }
}

#[component]
fn KeyRows(admin: String, you: bool) -> impl IntoView {
    let c = ctx();
    let path = format!("/admins/{}/passkeys", api::q(&admin));
    let data = fetch_on::<PasskeyList>(
        move || Some(path.clone()),
        Every::Kinds(&[
            "admin_passkey_add",
            "admin_passkey_remove",
            "admin_grant",
            "admin_revoke",
            "admin_credentials",
        ]),
    );
    let who = admin.clone();
    view! {
        {move || {
            let load = data.get();
            if let Some(e) = load.err {
                return view! { <ErrorNote err=e what="keys" /> }.into_any();
            }
            let Some(list) = load.data else {
                return view! { <Skeleton lines=2 /> }.into_any();
            };
            if list.passkeys.is_empty() {
                return view! {
                    <p class="muted small">{if you { "You have no passkeys or hardware keys yet." } else { "No passkeys or hardware keys." }}</p>
                }.into_any();
            }
            let who = who.clone();
            view! {
                <ul class="rows dense" aria-label="Passkeys and hardware keys">
                    {list.passkeys.into_iter().map(|k| {
                        let spec_key = k.clone();
                        let admin = who.clone();
                        view! {
                            <li class="row">
                                <Icon name=if k.kind.as_deref() == Some("hardware_key") { "key" } else { "shield" } />
                                <span class="strong">{k.label.clone()}</span>
                                <span class="chip">{kind_label(k.kind.as_deref())}</span>
                                {k.synced.then(|| view! { <span class="chip" title="The authenticator may copy this key to the owner's other devices">"synced"</span> })}
                                {k.attested.then(|| view! { <span class="chip" title="The key proved its maker with a certificate the panel trusts">"attested"</span> })}
                                {(!k.usable).then(|| view! { <span class="chip t-danger" title=k.note.clone().unwrap_or_default()><Icon name="danger" />"cannot sign in here"</span> })}
                                <span class="muted small">{format!("added {}", fmt::ago(k.added.wall_ms, c.clock.get_untracked()))}</span>
                                <span class="grow"></span>
                                <button class="btn sm danger-ghost" on:click=move |_| c.open(remove_spec(&admin, &spec_key, you))>"Remove"</button>
                            </li>
                        }
                    }).collect_view()}
                </ul>
            }.into_any()
        }}
    }
}

#[component]
fn MyKeys() -> impl IntoView {
    let c = ctx();
    let me = c
        .session
        .with_untracked(|s| s.as_ref().map(|s| s.admin.clone()))
        .unwrap_or_default();
    let label = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let webauthn = api::webauthn_ready();
    let grants = me.adapters.clone();
    let add = move |kind: &'static str| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        let name = label.get_untracked().trim().to_string();
        spawn_local(async move {
            match api::passkey_register(kind, &name).await {
                Ok(_) => {
                    label.set(String::new());
                    c.toast(
                        Tone::Good,
                        if kind == "hardware_key" {
                            "Hardware key added"
                        } else {
                            "Passkey added"
                        },
                        Some("You can sign in with it from the sign-in screen.".into()),
                        None,
                    );
                    c.bump();
                }
                Err(e) => c.toast(Tone::Bad, "The key was not added", Some(e.text()), None),
            }
            busy.set(false);
        });
    };
    let may = move |k: &str| grants.iter().any(|g| g == k);
    let may_passkey = may("passkey");
    let may_hardware = may("hardware_key");
    view! {
        <section class="card">
            <header class="card-head">
                <Icon name="shield" />
                <h2>"Your passkeys and hardware keys"</h2>
            </header>
            {c.demo.then(|| view! { <p class="muted">"Passkeys are managed on a real panel, not in the demo."</p> })}
            {(!c.demo).then(|| view! {
                <KeyRows admin=me.id.clone() you=true />
                {if !may_passkey && !may_hardware {
                    view! { <p class="hint">"Passkeys and hardware keys are not among your sign-in adapters. An admin with rights over you grants them."</p> }.into_any()
                } else if !webauthn {
                    view! { <p class="hint">"Open the panel on localhost (an SSH tunnel) or over HTTPS at its domain to add a key."</p> }.into_any()
                } else {
                    view! {
                        <div class="filters">
                            <div class="field inline grow">
                                <label for="pk-label" class="sr">"Name of the new key"</label>
                                <input id="pk-label" type="text" maxlength="64" placeholder="Name, such as Work laptop" prop:value=move || label.get() on:input=move |e| label.set(event_target_value(&e)) />
                            </div>
                            {may_passkey.then(|| view! {
                                <button class="btn sm primary" disabled=move || busy.get() on:click=move |_| add("passkey")><Icon name="plus" />"Add a passkey"</button>
                            })}
                            {may_hardware.then(|| view! {
                                <button class="btn sm" disabled=move || busy.get() on:click=move |_| add("hardware_key")><Icon name="key" />"Add a hardware key"</button>
                            })}
                        </div>
                        <p class="hint">"A hardware key keeps its key on the device; keys that sync to other devices are refused as hardware keys."</p>
                    }.into_any()
                }}
            })}
        </section>
    }
}

#[component]
pub fn AdminsPage() -> impl IntoView {
    let c = ctx();
    let show_revoked = RwSignal::new(false);
    let open_keys: RwSignal<Option<String>> = RwSignal::new(None);
    let admins = Memo::new(move |_| {
        c.state.with(|s| {
            let mut l: Vec<AdminInfo> = s
                .as_ref()
                .map(|s| s.admins.values().cloned().collect())
                .unwrap_or_default();
            l.sort_by(|a, b| {
                a.revoked
                    .is_some()
                    .cmp(&b.revoked.is_some())
                    .then(a.name.cmp(&b.name))
            });
            l
        })
    });
    let me = Memo::new(move |_| {
        c.session
            .with(|s| s.as_ref().map(|s| s.admin.id.clone()).unwrap_or_default())
    });
    let revoked =
        Memo::new(move |_| admins.with(|a| a.iter().filter(|x| x.revoked.is_some()).count()));
    view! {
        <Page
            title="Admins"
            sub="Who can see and change what. Rights apply to the whole comb, a zone or a level."
            actions=ViewFn::from(move || view! {
                <button class="btn sm primary" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::admin_grant(&st)) }><Icon name="plus" />"Grant"</button>
            })
        >
            {move || {
                if c.state.with(|s| s.is_none()) {
                    return view! { <Skeleton lines=5 /> }.into_any();
                }
                let list: Vec<AdminInfo> = admins.get().into_iter().filter(|a| show_revoked.get() || a.revoked.is_none()).collect();
                view! {
                    <div class="table-wrap">
                        <table class="table" aria-label="Admins">
                            <thead><tr>
                                <th scope="col">"Admin"</th><th scope="col">"Role"</th><th scope="col">"Scope"</th><th scope="col">"Signs in with"</th><th scope="col">"Granted"</th><th scope="col"><span class="sr">"Actions"</span></th>
                            </tr></thead>
                            <tbody>
                                {list.into_iter().map(|a| {
                                    let you = a.id == me.get_untracked();
                                    let id = a.id.clone();
                                    let keys_id = a.id.clone();
                                    let row_id = a.id.clone();
                                    let shown = Memo::new(move |_| open_keys.get().as_deref() == Some(row_id.as_str()));
                                    let weak = a.adapters.iter().all(|x| x == "password" || x == "otp");
                                    let gone = a.revoked.is_some();
                                    let list_id = a.id.clone();
                                    view! {
                                        <tr class:revoked=gone>
                                            <td>
                                                <span class="avatar sm" aria-hidden="true">{a.name.split_whitespace().filter_map(|w| w.chars().next()).take(2).collect::<String>().to_uppercase()}</span>
                                                <span class="strong">{a.name.clone()}</span>
                                                " "
                                                <span class="mono muted small">{a.id.clone()}</span>
                                                {you.then(|| view! { <span class="chip t-accent">"you"</span> })}
                                            </td>
                                            <td><span class=format!("chip role-{}", a.role)>{fmt::title(&a.role)}</span></td>
                                            <td>{fmt::title(&a.scope.label())}</td>
                                            <td>
                                                {a.adapters.iter().map(|x| fmt::words(x)).collect::<Vec<_>>().join(", ")}
                                                {weak.then(|| view! { <span class="chip t-danger" title="Password and one-time code only"><Icon name="danger" />"weak"</span> })}
                                            </td>
                                            <td class="muted">{match a.revoked {
                                                Some(r) => format!("revoked {}", fmt::ago(r.wall_ms, c.clock.get_untracked())),
                                                None => fmt::ago(a.granted.wall_ms, c.clock.get_untracked()),
                                            }}</td>
                                            <td class="r nowrap">
                                                {(!c.demo).then(|| view! {
                                                    <button class="btn sm ghost" aria-expanded=move || shown.get().to_string() on:click=move |_| {
                                                        let k = keys_id.clone();
                                                        open_keys.update(|o| *o = if o.as_deref() == Some(k.as_str()) { None } else { Some(k) });
                                                    }><Icon name="key" />"Keys"</button>
                                                })}
                                                {(!gone).then(|| view! {
                                                    <button class="btn sm danger-ghost" on:click=move |_| {
                                                        let mut spec = acts::admin_revoke(&id);
                                                        if you {
                                                            spec = spec.intro("This is you. You are signed out as soon as it applies.");
                                                        }
                                                        c.open(spec)
                                                    }>"Revoke"</button>
                                                })}
                                            </td>
                                        </tr>
                                        <Show when=move || shown.get()>
                                            <tr class="details">
                                                <td colspan="6"><KeyRows admin=list_id.clone() you=you /></td>
                                            </tr>
                                        </Show>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }.into_any()
            }}
            <label class="check-inline">
                <input type="checkbox" prop:checked=move || show_revoked.get() on:change=move |e| show_revoked.set(event_target_checked(&e)) />
                {move || format!("Show revoked ({})", revoked.get())}
            </label>
            <MyKeys />
        </Page>
    }
}
