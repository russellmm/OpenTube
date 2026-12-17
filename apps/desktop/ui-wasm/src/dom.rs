//! Ergonomic DOM helpers around `web_sys` for OpenTube's Rust WASM UI.

use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::{
    Document, Element, Event, HtmlElement, HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement,
    HtmlVideoElement, KeyboardEvent, MouseEvent, PointerEvent, Window,
};

pub fn window() -> Window {
    web_sys::window().expect("window exists")
}

pub fn document() -> Document {
    window().document().expect("document exists")
}

pub fn by_id(id: &str) -> Option<Element> {
    document().get_element_by_id(id)
}

pub fn by_id_html(id: &str) -> Option<HtmlElement> {
    by_id(id).and_then(|e| e.dyn_into().ok())
}

pub fn by_id_input(id: &str) -> Option<HtmlInputElement> {
    by_id(id).and_then(|e| e.dyn_into().ok())
}

pub fn by_id_select(id: &str) -> Option<HtmlSelectElement> {
    by_id(id).and_then(|e| e.dyn_into().ok())
}

pub fn by_id_textarea(id: &str) -> Option<HtmlTextAreaElement> {
    by_id(id).and_then(|e| e.dyn_into().ok())
}

pub fn by_id_video(id: &str) -> Option<HtmlVideoElement> {
    by_id(id).and_then(|e| e.dyn_into().ok())
}

pub fn main_el() -> Element {
    by_id("main-content").expect("#main-content exists")
}

pub fn on_click<F>(el: &Element, mut f: F)
where
    F: FnMut(MouseEvent) + 'static,
{
    let cb = Closure::<dyn FnMut(MouseEvent)>::new(move |ev: MouseEvent| f(ev));
    let _ = el.add_event_listener_with_callback("click", cb.as_ref().unchecked_ref());
    cb.forget();
}

pub fn on_click_id<F>(id: &str, f: F)
where
    F: FnMut(MouseEvent) + 'static,
{
    if let Some(el) = by_id(id) {
        on_click(&el, f);
    }
}

pub fn on_event<F>(el: &Element, event: &str, mut f: F)
where
    F: FnMut(Event) + 'static,
{
    let cb = Closure::<dyn FnMut(Event)>::new(move |ev: Event| f(ev));
    let _ = el.add_event_listener_with_callback(event, cb.as_ref().unchecked_ref());
    cb.forget();
}

pub fn on_change_id<F>(id: &str, f: F)
where
    F: FnMut(Event) + 'static,
{
    if let Some(el) = by_id(id) {
        on_event(&el, "change", f);
    }
}

pub fn on_input_id<F>(id: &str, f: F)
where
    F: FnMut(Event) + 'static,
{
    if let Some(el) = by_id(id) {
        on_event(&el, "input", f);
    }
}

pub fn on_keydown_doc<F>(mut f: F)
where
    F: FnMut(KeyboardEvent) + 'static,
{
    let cb = Closure::<dyn FnMut(KeyboardEvent)>::new(move |ev: KeyboardEvent| f(ev));
    let _ = document().add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
    cb.forget();
}

pub fn on_contextmenu<F>(el: &Element, mut f: F)
where
    F: FnMut(MouseEvent) + 'static,
{
    let cb = Closure::<dyn FnMut(MouseEvent)>::new(move |ev: MouseEvent| f(ev));
    let _ = el.add_event_listener_with_callback("contextmenu", cb.as_ref().unchecked_ref());
    cb.forget();
}

pub fn on_mouse<F>(el: &Element, event: &str, mut f: F)
where
    F: FnMut(MouseEvent) + 'static,
{
    let cb = Closure::<dyn FnMut(MouseEvent)>::new(move |ev: MouseEvent| f(ev));
    let _ = el.add_event_listener_with_callback(event, cb.as_ref().unchecked_ref());
    cb.forget();
}

pub fn on_pointer<F>(el: &Element, event: &str, mut f: F)
where
    F: FnMut(PointerEvent) + 'static,
{
    let cb = Closure::<dyn FnMut(PointerEvent)>::new(move |ev: PointerEvent| f(ev));
    let _ = el.add_event_listener_with_callback(event, cb.as_ref().unchecked_ref());
    cb.forget();
}

pub fn query_all(parent: &Element, selector: &str) -> Vec<Element> {
    let Ok(list) = parent.query_selector_all(selector) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.length() as usize);
    for i in 0..list.length() {
        if let Some(node) = list.item(i) {
            if let Ok(el) = node.dyn_into::<Element>() {
                out.push(el);
            }
        }
    }
    out
}

pub fn confirm(msg: &str) -> bool {
    window().confirm_with_message(msg).unwrap_or(false)
}

pub fn prompt(msg: &str, default: &str) -> Option<String> {
    window()
        .prompt_with_message_and_default(msg, default)
        .ok()
        .flatten()
}

pub fn toast(message: &str) {
    let Some(container) = by_id("toast-container") else {
        return;
    };
    let Ok(el) = document().create_element("div") else {
        return;
    };
    el.set_class_name("toast");
    el.set_text_content(Some(message));
    let _ = container.append_child(&el);

    let el_clone = el.clone();
    let cb = Closure::<dyn FnMut()>::once(move || {
        el_clone.remove();
    });
    let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(
        cb.as_ref().unchecked_ref(),
        3600,
    );
    cb.forget();
}
