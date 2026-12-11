use crate::api::ApiErr;
use crate::store::ctx;
use leptos::prelude::*;
use std::cell::RefCell;
use wasm_bindgen::JsCast;

pub fn icon_path(name: &str) -> &'static str {
    match name {
        "map" => {
            r#"<path d="M3 6.5l6-3 6 3 6-3v14l-6 3-6-3-6 3z"/><path d="M9 3.5v14M15 6.5v14"/>"#
        }
        "layers" => {
            r#"<path d="M12 3l9 5-9 5-9-5z"/><path d="M3 12.5l9 5 9-5"/><path d="M3 16.5l9 5 9-5"/>"#
        }
        "release" => r#"<path d="M4 17l6-6 4 4 6-7"/><path d="M14 8h6v6"/>"#,
        "bell" => {
            r#"<path d="M6 16v-5a6 6 0 0 1 12 0v5l1.5 2h-15z"/><path d="M10 21a2.2 2.2 0 0 0 4 0"/>"#
        }
        "activity" => r#"<path d="M3 12h4l3-8 4 16 3-8h4"/>"#,
        "logs" => r#"<path d="M6 3h9l4 4v14H6z"/><path d="M14 3v5h5M9 12.5h7M9 16.5h5"/>"#,
        "journal" => r#"<path d="M9 6h12M9 12h12M9 18h12"/><path d="M4 6h.01M4 12h.01M4 18h.01"/>"#,
        "conflict" => {
            r#"<circle cx="6" cy="6" r="2.5"/><circle cx="6" cy="18" r="2.5"/><circle cx="18" cy="12" r="2.5"/><path d="M6 8.5v7M8.3 7.3c4.2 1 6.9 2.4 7.4 4.2"/>"#
        }
        "coins" => {
            r#"<ellipse cx="12" cy="6" rx="7" ry="3"/><path d="M5 6v6c0 1.7 3.1 3 7 3s7-1.3 7-3V6"/><path d="M5 12v6c0 1.7 3.1 3 7 3s7-1.3 7-3v-6"/>"#
        }
        "users" => {
            r#"<circle cx="9" cy="8" r="3.5"/><path d="M2.5 20c.8-3.6 3.4-5.5 6.5-5.5s5.7 1.9 6.5 5.5"/><path d="M16 4.6a3.5 3.5 0 0 1 0 6.8M18.6 14.7c1.6.8 2.6 2.6 2.9 5.3"/>"#
        }
        "globe" => {
            r#"<circle cx="12" cy="12" r="9"/><path d="M3 12h18"/><path d="M12 3c2.5 2.6 3.8 5.6 3.8 9s-1.3 6.4-3.8 9c-2.5-2.6-3.8-5.6-3.8-9S9.5 5.6 12 3z"/>"#
        }
        "zap" => r#"<path d="M13 2.5L4.5 14H11l-1 7.5L18.5 10H12z"/>"#,
        "search" => r#"<circle cx="11" cy="11" r="6.5"/><path d="M20 20l-4.2-4.2"/>"#,
        "sun" => {
            r#"<circle cx="12" cy="12" r="4"/><path d="M12 2.5v2M12 19.5v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2.5 12h2M19.5 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4"/>"#
        }
        "moon" => r#"<path d="M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z"/>"#,
        "monitor" => {
            r#"<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/>"#
        }
        "x" => r#"<path d="M6 6l12 12M18 6L6 18"/>"#,
        "check" => r#"<path d="M5 12.5l4.5 4.5L19 7.5"/>"#,
        "danger" => r#"<path d="M12 3.5L2.5 20h19z"/><path d="M12 10v4.5M12 17.4v.1"/>"#,
        "outage" => {
            r#"<path d="M8.2 3h7.6L21 8.2v7.6L15.8 21H8.2L3 15.8V8.2z"/><path d="M9.2 9.2l5.6 5.6M14.8 9.2l-5.6 5.6"/>"#
        }
        "healthy" => r#"<circle cx="12" cy="12" r="9"/><path d="M8 12.5l3 3 5-6"/>"#,
        "split" => {
            r#"<path d="M2 8.5a15 15 0 0 1 4.6-2.9M9.8 4.7A15 15 0 0 1 22 8.5M5.5 12.3a10 10 0 0 1 3-1.9M15.4 10.6a10 10 0 0 1 3.1 1.7M9 16a5 5 0 0 1 6 0"/><path d="M12 20h.01M3 3l18 18"/>"#
        }
        "lock" => {
            r#"<rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>"#
        }
        "shield" => r#"<path d="M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6z"/>"#,
        "server" => {
            r#"<rect x="3" y="4" width="18" height="7" rx="1.5"/><rect x="3" y="13" width="18" height="7" rx="1.5"/><path d="M7 7.5h.01M7 16.5h.01"/>"#
        }
        "chevron" => r#"<path d="M9 6l6 6-6 6"/>"#,
        "down" => r#"<path d="M6 9l6 6 6-6"/>"#,
        "undo" => r#"<path d="M9 14L4 9l5-5"/><path d="M4 9h11a5 5 0 0 1 0 10h-3"/>"#,
        "keyboard" => {
            r#"<rect x="2.5" y="6" width="19" height="12" rx="2"/><path d="M6.5 10h.01M10 10h.01M14 10h.01M17.5 10h.01M7.5 14h9"/>"#
        }
        "logout" => r#"<path d="M15 4h4v16h-4"/><path d="M10 8l-4 4 4 4M6 12h10"/>"#,
        "plus" => r#"<path d="M12 5v14M5 12h14"/>"#,
        "minus" => r#"<path d="M5 12h14"/>"#,
        "fit" => r#"<path d="M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5"/>"#,
        "port" => {
            r#"<path d="M9 2.5v5M15 2.5v5M6 7.5h12v4a6 6 0 0 1-12 0z"/><path d="M12 17.5v4"/>"#
        }
        "clock" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>"#,
        "info" => r#"<circle cx="12" cy="12" r="9"/><path d="M12 11v5M12 7.9v.1"/>"#,
        "more" => {
            r#"<circle cx="5" cy="12" r="1.2"/><circle cx="12" cy="12" r="1.2"/><circle cx="19" cy="12" r="1.2"/>"#
        }
        "arrow" => r#"<path d="M5 12h14M13 6l6 6-6 6"/>"#,
        "hex" => r#"<path d="M12 2.5l8.2 4.75v9.5L12 21.5l-8.2-4.75v-9.5z"/>"#,
        "trash" => r#"<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>"#,
        "edit" => r#"<path d="M4 20h4L19 9l-4-4L4 16z"/>"#,
        "copy" => {
            r#"<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V5a1 1 0 0 0-1-1H5a1 1 0 0 0-1 1v10a1 1 0 0 0 1 1h3"/>"#
        }
        "key" => r#"<circle cx="8" cy="15" r="4"/><path d="M11 12l9-9M16 7l3 3M14 9l2 2"/>"#,
        "cpu" => {
            r#"<rect x="6" y="6" width="12" height="12" rx="1.5"/><path d="M9.5 2.5v3M14.5 2.5v3M9.5 18.5v3M14.5 18.5v3M2.5 9.5h3M2.5 14.5h3M18.5 9.5h3M18.5 14.5h3"/>"#
        }
        "box" => {
            r#"<path d="M3.5 7.5L12 3l8.5 4.5v9L12 21l-8.5-4.5z"/><path d="M3.5 7.5L12 12l8.5-4.5M12 12v9"/>"#
        }
        "pin" => {
            r#"<path d="M12 21s-7-6.2-7-11.5a7 7 0 0 1 14 0C19 14.8 12 21 12 21z"/><circle cx="12" cy="9.5" r="2.5"/>"#
        }
        "menu" => r#"<path d="M4 7h16M4 12h16M4 17h16"/>"#,
        "external" => {
            r#"<path d="M14 4h6v6M20 4l-9 9"/><path d="M18 14v5a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V7a1 1 0 0 1 1-1h5"/>"#
        }
        "pause" => r#"<path d="M8 5v14M16 5v14"/>"#,
        "play" => r#"<path d="M7 4.5v15l12-7.5z"/>"#,
        "dollar" => {
            r#"<path d="M12 2.5v19M16.5 6.5c-.8-1.3-2.5-2-4.5-2-2.6 0-4.5 1.3-4.5 3.3 0 4.7 9 2.3 9 7 0 2-1.9 3.4-4.5 3.4-2.1 0-3.9-.8-4.7-2.2"/>"#
        }
        "spark" => {
            r#"<path d="M12 3v4M12 17v4M3 12h4M17 12h4M5.6 5.6l2.8 2.8M15.6 15.6l2.8 2.8M5.6 18.4l2.8-2.8M15.6 8.4l2.8-2.8"/>"#
        }
        "eye" => {
            r#"<path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z"/><circle cx="12" cy="12" r="3"/>"#
        }
        "eye-off" => {
            r#"<path d="M10.6 5.6A9.6 9.6 0 0 1 12 5.5c6 0 9.5 6.5 9.5 6.5a17 17 0 0 1-2.6 3.5M6.6 6.6C3.9 8.3 2.5 12 2.5 12S6 18.5 12 18.5a9 9 0 0 0 5.4-1.6"/><path d="M3 3l18 18M9.9 9.9a3 3 0 0 0 4.2 4.2"/>"#
        }
        "network" => {
            r#"<circle cx="12" cy="5" r="2.5"/><circle cx="5" cy="18" r="2.5"/><circle cx="19" cy="18" r="2.5"/><path d="M10.8 7.2L6.2 15.8M13.2 7.2l4.6 8.6M7.5 18h9"/>"#
        }
        "database" => {
            r#"<ellipse cx="12" cy="5.5" rx="7.5" ry="3"/><path d="M4.5 5.5v13c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3v-13"/><path d="M4.5 12c0 1.7 3.4 3 7.5 3s7.5-1.3 7.5-3"/>"#
        }
        "upgrade" => {
            r#"<path d="M12 16V4M7 9l5-5 5 5"/><path d="M4 15v4a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-4"/>"#
        }
        "units" => {
            r#"<rect x="3.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="13.5" y="3.5" width="7" height="7" rx="1.5"/><rect x="3.5" y="13.5" width="7" height="7" rx="1.5"/><path d="M17 14v6M14 17h6"/>"#
        }
        "tunnel" => {
            r#"<path d="M3 20V11a9 9 0 0 1 18 0v9"/><path d="M7.5 20v-8.5a4.5 4.5 0 0 1 9 0V20"/><path d="M3 20h18"/>"#
        }
        "phone" => {
            r#"<path d="M5 3.5h3.5l1.8 4.6-2.3 1.4a11 11 0 0 0 6.5 6.5l1.4-2.3 4.6 1.8V19a1.5 1.5 0 0 1-1.6 1.5C10.5 20 4 13.5 3.5 5.1A1.5 1.5 0 0 1 5 3.5z"/>"#
        }
        "mail" => {
            r#"<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3.5 6.5L12 13l8.5-6.5"/>"#
        }
        "send" => r#"<path d="M21 3L10 14"/><path d="M21 3l-7 18-4-7-7-4z"/>"#,
        "message" => r#"<path d="M4 5h16v11H9l-5 4z"/><path d="M8 9.5h8M8 12.5h5"/>"#,
        "webhook" => {
            r#"<circle cx="6" cy="17" r="2.5"/><circle cx="18" cy="17" r="2.5"/><circle cx="12" cy="6" r="2.5"/><path d="M10.7 8.2L7.3 14.8M8.5 17h7M13.3 8.2l3.4 6.6"/>"#
        }
        "refresh" => {
            r#"<path d="M20 11a8 8 0 0 0-14.6-4.5L4 8"/><path d="M4 4v4h4"/><path d="M4 13a8 8 0 0 0 14.6 4.5L20 16"/><path d="M20 20v-4h-4"/>"#
        }
        "restore" => {
            r#"<path d="M3.5 12a8.5 8.5 0 1 0 2.5-6"/><path d="M3 3.5V8h4.5"/><path d="M12 8v4.5l3 2"/>"#
        }
        "move" => {
            r#"<path d="M4 12h16M16 8l4 4-4 4"/><rect x="2.5" y="4" width="6" height="5" rx="1"/>"#
        }
        "tag" => r#"<path d="M3.5 12.5V4h8.5l8.5 8.5-8 8z"/><circle cx="8" cy="8.5" r="1.3"/>"#,
        "queue" => r#"<path d="M4 6h16M4 10h16M4 14h10M4 18h7"/><path d="M17 15l3 3-3 3"/>"#,
        "flag" => r#"<path d="M5 21V4M5 4.5h12l-2.5 4 2.5 4H5"/>"#,
        "ack" => r#"<path d="M3 12.5l4 4L15 8.5"/><path d="M11 15.5l1 1 8-8"/>"#,
        _ => r#"<circle cx="12" cy="12" r="3"/>"#,
    }
}

#[component]
pub fn Icon(#[prop(into)] name: String, #[prop(optional, into)] class: String) -> impl IntoView {
    let cls = if class.is_empty() {
        "icon".to_string()
    } else {
        format!("icon {class}")
    };
    view! {
        <svg class=cls viewBox="0 0 24 24" aria-hidden="true" focusable="false" inner_html=icon_path(&name)></svg>
    }
}

pub fn status_icon(status: &str) -> &'static str {
    match status {
        "outage" => "outage",
        "danger" => "danger",
        "healthy" => "healthy",
        "critical" => "outage",
        "warning" => "danger",
        _ => "info",
    }
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "outage" => "Outage",
        "danger" => "Danger",
        "healthy" => "Healthy",
        "critical" => "Critical",
        "warning" => "Warning",
        "info" => "Info",
        _ => "Unknown",
    }
}

#[component]
pub fn Badge(#[prop(into)] status: Signal<String>, #[prop(optional)] quiet: bool) -> impl IntoView {
    view! {
        <span class=move || format!("badge s-{}{}", status.get(), if quiet { " quiet" } else { "" })>
            {move || view! { <Icon name=status_icon(&status.get()) /> }}
            <span>{move || status_label(&status.get())}</span>
        </span>
    }
}

#[component]
pub fn Chip(
    #[prop(into)] text: String,
    #[prop(optional, into)] tone: String,
    #[prop(optional, into)] icon: String,
) -> impl IntoView {
    let cls = if tone.is_empty() {
        "chip".to_string()
    } else {
        format!("chip t-{tone}")
    };
    view! {
        <span class=cls>
            {(!icon.is_empty()).then(|| view! { <Icon name=icon.clone() /> })}
            {text}
        </span>
    }
}

pub fn level_tone(v: f64) -> &'static str {
    if v >= 95.0 {
        "bad"
    } else if v >= 85.0 {
        "warn"
    } else {
        "ok"
    }
}

#[component]
pub fn Meter(
    #[prop(into)] label: String,
    #[prop(into)] value: Signal<f64>,
    #[prop(optional, into)] detail: Option<Signal<String>>,
    #[prop(optional)] compact: bool,
) -> impl IntoView {
    let aria = label.clone();
    view! {
        <div class=move || format!("meter-row{}", if compact { " compact" } else { "" })>
            <span class="meter-label">{label}</span>
            <span
                class=move || format!("meter t-{}", level_tone(value.get()))
                role="meter"
                aria-label=aria
                aria-valuemin="0"
                aria-valuemax="100"
                aria-valuenow=move || format!("{:.0}", value.get())
            >
                <span class="meter-fill" style:width=move || format!("{:.1}%", value.get().clamp(0.0, 100.0))></span>
            </span>
            <span class="meter-value num">
                {move || format!("{:.0}%", value.get())}
                {move || detail.map(|d| view! { <span class="meter-detail">{d.get()}</span> })}
            </span>
        </div>
    }
}

#[component]
pub fn Skeleton(#[prop(optional)] lines: usize, #[prop(optional)] block: bool) -> impl IntoView {
    let n = if lines == 0 { 3 } else { lines };
    view! {
        <div class="skeleton" aria-busy="true" aria-label="Loading">
            {block.then(|| view! { <div class="sk sk-block"></div> })}
            {(0..n).map(|i| view! { <div class="sk" style:width=format!("{}%", 92 - (i * 17) % 45)></div> }).collect_view()}
        </div>
    }
}

#[component]
pub fn Empty(
    #[prop(into)] title: String,
    #[prop(optional, into)] text: String,
    #[prop(optional, into)] icon: String,
    #[prop(optional)] children: Option<Children>,
) -> impl IntoView {
    let icon = if icon.is_empty() {
        "spark".to_string()
    } else {
        icon
    };
    view! {
        <div class="empty">
            <div class="empty-icon"><Icon name=icon /></div>
            <p class="empty-title">{title}</p>
            {(!text.is_empty()).then(|| view! { <p class="empty-text">{text.clone()}</p> })}
            {children.map(|c| c())}
        </div>
    }
}

#[component]
pub fn ErrorNote(#[prop(into)] err: ApiErr, #[prop(optional, into)] what: String) -> impl IntoView {
    let c = ctx();
    if err.unavailable() {
        let text = if what.is_empty() {
            err.text()
        } else {
            what.clone()
        };
        return view! {
            <Empty title="Not configured on this panel" text=text icon="info" />
        }
        .into_any();
    }
    let msg = err.text();
    view! {
        <div class="inline-error" role="alert">
            <Icon name="danger" />
            <div>
                <p>{msg}</p>
                <button class="btn ghost sm" on:click=move |_| c.bump()>"Try again"</button>
            </div>
        </div>
    }
    .into_any()
}

#[component]
pub fn Kv(#[prop(into)] k: String, children: Children) -> impl IntoView {
    view! {
        <div class="kv">
            <dt>{k}</dt>
            <dd>{children()}</dd>
        </div>
    }
}

#[component]
pub fn Section(
    #[prop(into)] title: String,
    #[prop(optional, into)] count: Option<Signal<String>>,
    #[prop(optional, into)] actions: Option<ViewFn>,
    children: Children,
) -> impl IntoView {
    view! {
        <section class="section">
            <header class="section-head">
                <h3>{title}</h3>
                {move || count.map(|c| view! { <span class="count">{c.get()}</span> })}
                <span class="grow"></span>
                {actions.map(|a| a.run())}
            </header>
            {children()}
        </section>
    }
}

thread_local! {
    static FOCUS: RefCell<Vec<web_sys::Element>> = const { RefCell::new(Vec::new()) };
}

pub fn remember_focus() {
    if let Some(el) = document().active_element() {
        FOCUS.with(|f| f.borrow_mut().push(el));
    }
}

pub fn restore_focus() {
    let el = FOCUS.with(|f| f.borrow_mut().pop());
    if let Some(el) = el.and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        && el.is_connected()
    {
        let _ = el.focus();
    }
}

#[component]
pub fn Modal(
    #[prop(into)] label: String,
    on_close: Callback<()>,
    #[prop(optional, into)] class: String,
    children: Children,
) -> impl IntoView {
    let el = NodeRef::<leptos::html::Dialog>::new();
    remember_focus();
    Effect::new(move |_| {
        if let Some(d) = el.get()
            && !d.open()
        {
            let _ = d.show_modal();
        }
    });
    on_cleanup(restore_focus);
    let cls = format!("modal {class}");
    view! {
        <dialog
            node_ref=el
            class=cls
            aria-label=label
            on:cancel=move |e: web_sys::Event| {
                e.prevent_default();
                on_close.run(());
            }
            on:mousedown=move |e: web_sys::MouseEvent| {
                let me = el.get().map(|d| d.unchecked_into::<web_sys::EventTarget>());
                if e.target().is_some() && e.target() == me {
                    on_close.run(());
                }
            }
        >
            <div class="modal-body">{children()}</div>
        </dialog>
    }
}

pub fn focus_id(id: &'static str) {
    request_animation_frame(move || {
        if let Some(el) = document()
            .get_element_by_id(id)
            .and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = el.focus();
        }
    });
}
