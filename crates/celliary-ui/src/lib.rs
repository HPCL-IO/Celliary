mod api;
mod demo;
mod dto;
mod fmt;
mod live;
mod map;
mod store;
mod ui;

use leptos::prelude::*;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    store::Ctx::init();
    if let Some(el) = document().get_element_by_id("boot") {
        el.remove();
    }
    mount_to_body(ui::shell::App);
}
