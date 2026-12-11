use crate::api::{self, ApiErr};
use crate::dto::{ActionResult, Preview};
use crate::store::*;
use crate::ui::kit::*;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};
use std::time::Duration;

#[component]
pub fn ActionHost() -> impl IntoView {
    let c = ctx();
    move || {
        c.dialog
            .get()
            .map(|spec| view! { <ActionModal spec=spec /> })
    }
}

fn field_view(f: Field, values: RwSignal<Values>, first: bool) -> AnyView {
    let id = format!("f-{}", f.key);
    let key = f.key.clone();
    let k2 = key.clone();
    let get = move || values.with(|v| v.get(&k2).cloned().unwrap_or_default());
    let set = move |s: String| {
        values.update(|v| {
            v.insert(key.clone(), s);
        })
    };
    let hint = f.hint.clone().map(|h| view! { <p class="hint">{h}</p> });
    let label = f.label.clone();
    match f.kind {
        FieldKind::Text | FieldKind::Mono | FieldKind::Number | FieldKind::DateTime => {
            let ty = match f.kind {
                FieldKind::Number => "number",
                FieldKind::DateTime => "datetime-local",
                _ => "text",
            };
            let mono = matches!(f.kind, FieldKind::Mono);
            view! {
                <div class="field">
                    <label for=id.clone()>{label}</label>
                    <input
                        id=id
                        type=ty
                        class:mono=mono
                        autocomplete="off"
                        spellcheck="false"
                        autofocus=first
                        prop:value=get
                        on:input=move |e| set(event_target_value(&e))
                    />
                    {hint}
                </div>
            }
            .into_any()
        }
        FieldKind::Secret => {
            let shown = RwSignal::new(false);
            view! {
                <div class="field">
                    <label for=id.clone()>{label}</label>
                    <div class="secret-input">
                        <input
                            id=id
                            type=move || if shown.get() { "text" } else { "password" }
                            class="mono"
                            autocomplete="new-password"
                            spellcheck="false"
                            autofocus=first
                            prop:value=get
                            on:input=move |e| set(event_target_value(&e))
                        />
                        <button
                            type="button"
                            class="icon-btn sm"
                            aria-pressed=move || shown.get().to_string()
                            aria-label=move || if shown.get() { "Hide the value" } else { "Show the value" }
                            on:click=move |_| shown.update(|v| *v = !*v)
                        >
                            {move || view! { <Icon name=if shown.get() { "eye-off" } else { "eye" } /> }}
                        </button>
                    </div>
                    {hint}
                </div>
            }
            .into_any()
        }
        FieldKind::Area => view! {
            <div class="field">
                <label for=id.clone()>{label}</label>
                <textarea
                    id=id
                    class="mono"
                    rows="6"
                    spellcheck="false"
                    autocomplete="off"
                    autofocus=first
                    prop:value=get
                    on:input=move |e| set(event_target_value(&e))
                ></textarea>
                {hint}
            </div>
        }
        .into_any(),
        FieldKind::Select(opts) => view! {
            <div class="field">
                <label for=id.clone()>{label}</label>
                <select id=id autofocus=first prop:value=get on:change=move |e| set(event_target_value(&e))>
                    {opts.into_iter().map(|(v, l)| {
                        let on = v == f.value;
                        view! { <option value=v selected=on>{l}</option> }
                    }).collect_view()}
                </select>
                {hint}
            </div>
        }
        .into_any(),
        FieldKind::Checks(opts) => {
            let k3 = f.key.clone();
            view! {
                <fieldset class="field checks">
                    <legend>{label}</legend>
                    <div class="check-row">
                        {opts
                            .into_iter()
                            .map(|(v, l)| {
                                let v2 = v.clone();
                                let v3 = v.clone();
                                let k4 = k3.clone();
                                let k5 = k3.clone();
                                let checked = move || values.with(|m| m.get(&k4).is_some_and(|s| s.split(',').any(|x| x == v2)));
                                view! {
                                    <label class="check">
                                        <input
                                            type="checkbox"
                                            prop:checked=checked
                                            on:change=move |e| {
                                                let on = event_target_checked(&e);
                                                let v = v3.clone();
                                                values.update(|m| {
                                                    let cur = m.get(&k5).cloned().unwrap_or_default();
                                                    let mut list: Vec<String> = cur.split(',').filter(|x| !x.is_empty() && *x != v).map(str::to_string).collect();
                                                    if on {
                                                        list.push(v);
                                                    }
                                                    m.insert(k5.clone(), list.join(","));
                                                });
                                            }
                                        />
                                        <span>{l}</span>
                                    </label>
                                }
                            })
                            .collect_view()}
                    </div>
                    {hint}
                </fieldset>
            }
            .into_any()
        }
    }
}

#[component]
fn ActionModal(spec: ActionSpec) -> impl IntoView {
    let c = ctx();
    let init: Values = spec
        .fields
        .iter()
        .map(|f| (f.key.clone(), f.value.clone()))
        .collect();
    let pristine = init.clone();
    let values = RwSignal::new(init);
    let tried = RwSignal::new(false);
    let touched = Memo::new(move |was: Option<&bool>| {
        was.copied().unwrap_or(false) || values.with(|v| *v != pristine)
    });
    let build = spec.build.clone();
    let built = Memo::new(move |_| values.with(|v| build(v)));
    let split_ok = RwSignal::new(false);
    let preview: RwSignal<Option<Result<Preview, ApiErr>>> = RwSignal::new(None);
    let checking = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let failure: RwSignal<Option<String>> = RwSignal::new(None);
    let force_split = RwSignal::new(false);
    let seq = StoredValue::new(0u64);
    let close = Callback::new(move |_| c.dialog.set(None));
    let direct = spec.direct;
    let typed_word = spec.typed.clone();
    let typed = RwSignal::new(String::new());
    let tw = typed_word.clone();
    let typed_ok = Memo::new(move |_| {
        tw.as_ref()
            .is_none_or(|w| typed.with(|t| t.trim() == w.as_str()))
    });

    Effect::new(move |_| {
        let action = built.get();
        let confirmed = split_ok.get();
        failure.set(None);
        if direct {
            checking.set(false);
            return;
        }
        let Ok(action) = action else {
            preview.set(None);
            checking.set(false);
            return;
        };
        let n = seq.get_value() + 1;
        seq.set_value(n);
        checking.set(true);
        set_timeout(
            move || {
                if seq.try_get_value() != Some(n) {
                    return;
                }
                spawn_local(async move {
                    let r = api::post::<Preview>(
                        "/actions/preview",
                        &json!({ "action": action, "split_confirmed": confirmed }),
                    )
                    .await
                    .map(|mut p| {
                        if p.unreachable.is_empty() && confirmed {
                            p.unreachable = preview
                                .try_with_untracked(|o| match o {
                                    Some(Ok(o)) => o.unreachable.clone(),
                                    _ => Vec::new(),
                                })
                                .unwrap_or_default();
                        }
                        p
                    });
                    if seq.try_get_value() == Some(n) {
                        preview.try_set(Some(r));
                        checking.try_set(false);
                    }
                });
            },
            Duration::from_millis(220),
        );
    });

    let needs_split = Memo::new(move |_| {
        force_split.get()
            || preview.with(|p| matches!(p, Some(Ok(p)) if p.needs_split_confirmation))
            || (split_ok.get() && preview.with(|p| p.is_some()))
    });
    let can = Memo::new(move |_| {
        if busy.get() || checking.get() || built.with(|b| b.is_err()) || !typed_ok.get() {
            return false;
        }
        if direct {
            return true;
        }
        preview.with(|p| match p {
            Some(Ok(p)) => {
                p.error.is_none()
                    && !p.needs_root
                    && (p.allowed || (p.needs_split_confirmation && split_ok.get()))
            }
            _ => false,
        }) && (!needs_split.get() || split_ok.get())
    });

    let title = spec.title.clone();
    let then = spec.then.clone();
    let done = spec.done.clone();
    let confirm = move || {
        tried.set(true);
        if !can.get_untracked() {
            return;
        }
        let Ok(action) = built.get_untracked() else {
            return;
        };
        busy.set(true);
        let title = title.clone();
        let then = then.clone();
        if direct {
            let done = done.clone();
            spawn_local(async move {
                let method = action
                    .get("method")
                    .and_then(Value::as_str)
                    .unwrap_or("POST")
                    .to_string();
                let path = action
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let body = action.get("body").cloned().unwrap_or(Value::Null);
                let body = (!body.is_null()).then_some(body);
                match api::call(&method, &path, body.as_ref(), true).await {
                    Ok(v) => {
                        c.dialog.set(None);
                        let committed = v.get("committed").and_then(Value::as_bool);
                        let detail = match committed {
                            Some(true) => Some("Committed on two sites.".to_string()),
                            Some(false) => Some(
                                "Written to the journal. Waiting for a second site to hold it."
                                    .to_string(),
                            ),
                            None => None,
                        };
                        match &done {
                            Some(f) => f(v),
                            None => c.toast(Tone::Good, format!("{title}: done"), detail, None),
                        }
                        c.bump();
                        refresh_overview();
                        refresh_state();
                        if let Some(t) = then {
                            c.go(t);
                        }
                    }
                    Err(e) => {
                        busy.try_set(false);
                        failure.try_set(Some(e.text()));
                    }
                }
            });
            return;
        }
        let done = done.clone();
        spawn_local(async move {
            let body = json!({ "action": action, "split_confirmed": split_ok.get_untracked() });
            match api::post::<ActionResult>("/actions", &body).await {
                Ok(r) => {
                    c.dialog.set(None);
                    let detail = if r.committed {
                        "Committed on two sites."
                    } else {
                        "Written to the journal. Waiting for a second site to hold it."
                    };
                    match &done {
                        Some(f) => f(json!({ "committed": r.committed })),
                        None => c.toast(
                            Tone::Good,
                            format!("{title}: done"),
                            Some(detail.to_string()),
                            r.undo,
                        ),
                    }
                    c.bump();
                    refresh_overview();
                    refresh_state();
                    if let Some(t) = then {
                        c.go(t);
                    }
                }
                Err(e) => {
                    busy.try_set(false);
                    if e.code == "split_confirmation_needed" {
                        force_split.try_set(true);
                        failure.try_set(Some("Some cells are unreachable. Confirm that you understand the risk, then try again.".into()));
                    } else {
                        failure.try_set(Some(e.text()));
                    }
                }
            }
        });
    };
    let confirm2 = confirm.clone();
    let confirm3 = confirm.clone();

    let fields = spec.fields.clone();
    let has_fields = !fields.is_empty();
    let danger = spec.danger;
    let verb = spec.verb.clone();
    let intro = spec.intro.clone();
    let heading = spec.title.clone();
    let notes = spec.notes.clone();

    view! {
        <Modal label=spec.title.clone() on_close=close class="action-modal">
            <header class="modal-head">
                <div class=if danger { "modal-icon danger" } else { "modal-icon" }>
                    <Icon name=if danger { "danger" } else { "check" } />
                </div>
                <h2>{heading}</h2>
                <button class="icon-btn" aria-label="Close" on:click=move |_| close.run(())>
                    <Icon name="x" />
                </button>
            </header>
            <div class="modal-scroll">
                {intro.map(|i| view! { <p class="lead">{i}</p> })}
                {has_fields
                    .then(|| {
                        view! {
                            <form
                                class="fields"
                                on:submit=move |e| {
                                    e.prevent_default();
                                    confirm2();
                                }
                            >
                                {fields.into_iter().enumerate().map(|(i, f)| field_view(f, values, i == 0)).collect_view()}
                                <button type="submit" hidden tabindex="-1">"Submit"</button>
                            </form>
                        }
                    })}
                {move || built.with(|b| b.as_ref().err().cloned()).filter(|_| has_fields && (touched.get() || tried.get())).map(|e| view! { <p class="field-error" role="status">{e}</p> })}
                <section class="consequences" aria-live="polite" aria-busy=move || checking.get().to_string()>
                    <h3>"What will happen"</h3>
                    {move || {
                        if direct {
                            if notes.is_empty() {
                                return view! { <p class="muted">"Nothing else changes."</p> }.into_any();
                            }
                            return view! {
                                <ul class="conseq">
                                    {notes.iter().map(|x| view! { <li><Icon name="chevron" />{x.clone()}</li> }).collect_view()}
                                </ul>
                            }.into_any();
                        }
                        if built.with(|b| b.is_err()) {
                            return view! { <p class="muted">"Fill in the form to see the consequences."</p> }.into_any();
                        }
                        match preview.get() {
                            None => view! { <Skeleton lines=3 /> }.into_any(),
                            Some(Err(e)) => view! { <div class="inline-error"><Icon name="danger" /><p>{e.text()}</p></div> }.into_any(),
                            Some(Ok(p)) => view! {
                                <PreviewView p=p />
                                {(!notes.is_empty()).then(|| view! {
                                    <ul class="conseq">
                                        {notes.iter().map(|x| view! { <li><Icon name="chevron" />{x.clone()}</li> }).collect_view()}
                                    </ul>
                                })}
                            }.into_any(),
                        }
                    }}
                </section>
                {typed_word.clone().map(|w| {
                    let w2 = w.clone();
                    view! {
                        <div class="field typed-confirm">
                            <label for="typed-confirm">"Type " <span class="mono strong">{w}</span> " to confirm"</label>
                            <input
                                id="typed-confirm"
                                class="mono"
                                autocomplete="off"
                                spellcheck="false"
                                autofocus=!has_fields
                                placeholder=w2
                                prop:value=move || typed.get()
                                on:input=move |e| typed.set(event_target_value(&e))
                                on:keydown=move |e: leptos::ev::KeyboardEvent| {
                                    if e.key() == "Enter" {
                                        e.prevent_default();
                                        confirm3();
                                    }
                                }
                            />
                        </div>
                    }
                })}
                {move || failure.get().map(|f| view! { <div class="inline-error" role="alert"><Icon name="danger" /><p>{f}</p></div> })}
            </div>
            <footer class="modal-foot">
                <Show when=move || needs_split.get()>
                    <label class="split-confirm">
                        <input type="checkbox" prop:checked=move || split_ok.get() on:change=move |e| split_ok.set(event_target_checked(&e)) />
                        <span>
                            "Some cells are unreachable. This change may conflict with one made on the other side; "
                            "I confirm it anyway."
                        </span>
                    </label>
                </Show>
                <span class="grow"></span>
                <button class="btn ghost" on:click=move |_| close.run(())>"Cancel"</button>
                <button
                    class=if danger { "btn danger" } else { "btn primary" }
                    disabled=move || !can.get()
                    aria-busy=move || busy.get().to_string()
                    on:click=move |_| confirm()
                >
                    {move || if busy.get() { "Working…".to_string() } else { verb.clone() }}
                </button>
            </footer>
        </Modal>
    }
}

#[component]
pub fn RevealHost() -> impl IntoView {
    let c = ctx();
    move || c.reveal.get().map(|r| view! { <RevealModal r=r /> })
}

#[component]
fn RevealModal(r: Reveal) -> impl IntoView {
    let c = ctx();
    let copied = RwSignal::new(false);
    let seen = RwSignal::new(false);
    let value = r.value.clone();
    let close = Callback::new(move |_| c.reveal.set(None));
    let copy = move |_| {
        let v = value.clone();
        let clip = window().navigator().clipboard();
        let p = clip.write_text(&v);
        spawn_local(async move {
            let ok = wasm_bindgen_futures::JsFuture::from(p).await.is_ok();
            copied.try_set(ok);
            if !ok {
                c.toast(
                    Tone::Bad,
                    "Copy failed",
                    Some("Select the text and copy it by hand.".into()),
                    None,
                );
            }
        });
    };
    let select = move |e: leptos::ev::FocusEvent| {
        use wasm_bindgen::JsCast;
        if let Some(t) = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlTextAreaElement>().ok())
        {
            t.select();
        }
    };
    view! {
        <Modal label=r.title.clone() on_close=close class="action-modal reveal">
            <header class="modal-head">
                <div class="modal-icon"><Icon name="key" /></div>
                <h2>{r.title.clone()}</h2>
                <button class="icon-btn" aria-label="Close" on:click=move |_| close.run(())>
                    <Icon name="x" />
                </button>
            </header>
            <div class="modal-scroll">
                <div class="note warn" role="alert">
                    <Icon name="danger" />
                    <p><strong>"Shown once. "</strong>{r.note.clone()}</p>
                </div>
                <div class="field">
                    <label for="reveal-value">{r.label.clone()}</label>
                    <textarea id="reveal-value" class="mono reveal-value" rows="5" readonly=true spellcheck="false" on:focus=select>{r.value.clone()}</textarea>
                </div>
                <label class="check-inline">
                    <input type="checkbox" prop:checked=move || seen.get() on:change=move |e| seen.set(event_target_checked(&e)) />
                    <span>"I have stored it somewhere safe."</span>
                </label>
            </div>
            <footer class="modal-foot">
                <span class="grow"></span>
                <button class="btn" on:click=copy autofocus=true>
                    {move || view! { <Icon name=if copied.get() { "check" } else { "copy" } /> }}
                    {move || if copied.get() { "Copied" } else { "Copy" }}
                </button>
                <button class="btn primary" disabled=move || !seen.get() && !copied.get() on:click=move |_| close.run(())>"Done"</button>
            </footer>
        </Modal>
    }
}

#[component]
fn PreviewView(p: Preview) -> impl IntoView {
    let undo = p.undo.is_some();
    view! {
        <div class="preview">
            {p.error.clone().map(|e| view! { <div class="inline-error" role="alert"><Icon name="outage" /><p>"Not allowed: " {e}</p></div> })}
            {p.needs_root.then(|| view! {
                <div class="note warn">
                    <Icon name="key" />
                    <p>"This change needs signatures from the root of trust. Sign it with the root adapter from the command line; the panel cannot send it alone."</p>
                </div>
            })}
            {(!p.unreachable.is_empty()).then(|| {
                let list = p.unreachable.join(", ");
                view! {
                    <div class="note split">
                        <Icon name="split" />
                        <p>"Unreachable now: " <strong>{list}</strong> ". This change cannot be merged cleanly if they act on the same thing."</p>
                    </div>
                }
            })}
            {if p.consequences.is_empty() {
                view! { <p class="muted">"Nothing else changes."</p> }.into_any()
            } else {
                view! {
                    <ul class="conseq">
                        {p.consequences.iter().map(|x| {
                            let moves = x.contains(": moves from") || x.contains(": stops on") || x.contains(": starts on");
                            view! { <li class:moves=moves><Icon name=if moves { "arrow" } else { "chevron" } />{x.clone()}</li> }
                        }).collect_view()}
                    </ul>
                }.into_any()
            }}
            <p class="undo-note">
                <Icon name=if undo { "undo" } else { "info" } />
                {if undo { "You can undo this from the notice that follows." } else { "This cannot be undone from the panel." }}
            </p>
        </div>
    }
}

pub fn run_undo(action: Value) {
    let c = ctx();
    spawn_local(async move {
        match api::post::<ActionResult>(
            "/actions",
            &json!({ "action": action, "split_confirmed": false }),
        )
        .await
        {
            Ok(_) => {
                c.toast(Tone::Info, "Undone", None, None);
                c.bump();
                refresh_overview();
                refresh_state();
            }
            Err(e) => c.toast(Tone::Bad, "Undo failed", Some(e.text()), None),
        }
    });
}

#[component]
pub fn Toasts() -> impl IntoView {
    let c = ctx();
    view! {
        <div class="toasts" role="status" aria-live="polite">
            <For each=move || c.toasts.get() key=|t| t.id let:t>
                {
                    let id = t.id;
                    let undo = t.undo.clone();
                    let tone = match t.tone {
                        Tone::Good => "good",
                        Tone::Bad => "bad",
                        Tone::Info => "info",
                    };
                    view! {
                        <div class=format!("toast t-{tone}")>
                            <Icon name=match t.tone { Tone::Good => "check", Tone::Bad => "danger", Tone::Info => "info" } />
                            <div class="toast-text">
                                <p>{t.text.clone()}</p>
                                {t.detail.clone().map(|d| view! { <p class="muted">{d}</p> })}
                            </div>
                            {undo.map(|u| view! {
                                <button class="btn sm" on:click=move |_| {
                                    c.toasts.update(|l| l.retain(|x| x.id != id));
                                    run_undo(u.clone());
                                }>
                                    <Icon name="undo" />
                                    "Undo"
                                </button>
                            })}
                            <button class="icon-btn sm" aria-label="Dismiss" on:click=move |_| c.toasts.update(|l| l.retain(|x| x.id != id))>
                                <Icon name="x" />
                            </button>
                        </div>
                    }
                }
            </For>
        </div>
    }
}
