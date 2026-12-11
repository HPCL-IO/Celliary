use crate::dto::Change;
use crate::store::{Ctx, Live, refresh_overview, refresh_state_at};
use leptos::prelude::*;
use std::cell::RefCell;
use std::time::Duration;
use wasm_bindgen::prelude::*;
use web_sys::{EventSource, MessageEvent};

struct Stream {
    source: EventSource,
    _on_version: Closure<dyn FnMut(MessageEvent)>,
    _on_tick: Closure<dyn FnMut(MessageEvent)>,
    _on_open: Closure<dyn FnMut(web_sys::Event)>,
    _on_error: Closure<dyn FnMut(web_sys::Event)>,
}

thread_local! {
    static STREAM: RefCell<Option<Stream>> = const { RefCell::new(None) };
    static TICKER: RefCell<Option<IntervalHandle>> = const { RefCell::new(None) };
    static LAST: RefCell<f64> = const { RefCell::new(0.0) };
}

fn heard() {
    LAST.with(|l| *l.borrow_mut() = js_sys::Date::now());
}

fn tick(c: Ctx, version: bool) {
    heard();
    if version {
        c.version.update(|v| *v += 1);
    }
    c.pulse.update(|p| *p += 1);
    if c.pulse.get_untracked().is_multiple_of(5) {
        c.slow.update(|s| *s += 1);
    }
    refresh_overview();
}

pub fn start(c: Ctx) {
    stop();
    refresh_overview();
    if c.demo {
        c.live.set(Live::Demo);
        let h = set_interval_with_handle(
            move || {
                let changed = crate::demo::tick();
                if changed {
                    c.change.set(None);
                }
                tick(c, changed);
            },
            Duration::from_millis(2000),
        );
        if let Ok(h) = h {
            TICKER.with(|t| *t.borrow_mut() = Some(h));
        }
        return;
    }
    let Some(token) = c
        .session
        .with_untracked(|s| s.as_ref().map(|s| s.token.clone()))
    else {
        return;
    };
    c.live.set(Live::Connecting);
    let Ok(source) = EventSource::new(&crate::api::events_url(&token)) else {
        c.live.set(Live::Lost);
        return;
    };
    let on_version = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
        let change = e
            .data()
            .as_string()
            .and_then(|s| serde_json::from_str::<Change>(&s).ok());
        if let Some(ch) = &change
            && ch.version > 0
        {
            refresh_state_at(ch.version);
        }
        c.change.set(change);
        tick(c, true);
    });
    let on_tick = Closure::<dyn FnMut(MessageEvent)>::new(move |_| tick(c, false));
    let on_open = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        heard();
        c.live.set(Live::On);
    });
    let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
        c.live.set(Live::Lost);
    });
    let _ = source.add_event_listener_with_callback("version", on_version.as_ref().unchecked_ref());
    let _ = source.add_event_listener_with_callback("tick", on_tick.as_ref().unchecked_ref());
    source.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    source.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    STREAM.with(|s| {
        *s.borrow_mut() = Some(Stream {
            source,
            _on_version: on_version,
            _on_tick: on_tick,
            _on_open: on_open,
            _on_error: on_error,
        });
    });
    let h = set_interval_with_handle(
        move || {
            let quiet = LAST.with(|l| js_sys::Date::now() - *l.borrow());
            if quiet > 10_000.0 {
                tick(c, false);
                if c.live.get_untracked() == Live::On {
                    c.live.set(Live::Lost);
                }
            }
        },
        Duration::from_millis(5000),
    );
    if let Ok(h) = h {
        TICKER.with(|t| *t.borrow_mut() = Some(h));
    }
}

pub fn stop() {
    STREAM.with(|s| {
        if let Some(st) = s.borrow_mut().take() {
            st.source.close();
        }
    });
    TICKER.with(|t| {
        if let Some(h) = t.borrow_mut().take() {
            h.clear();
        }
    });
}
