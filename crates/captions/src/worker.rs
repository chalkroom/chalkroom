//! The captions Web Worker: the page posts the model once, then stretches of speech; the
//! text is posted back. Everything stays inside the tab: this worker opens no connection,
//! reads no storage and logs no text.
//!
//! Page → worker: `{ kind: "load", weights: Uint8Array }`,
//! `{ kind: "transcribe", id, samples: Float32Array (16 kHz mono), language: string | null }`.
//! Worker → page: `{ kind: "started" }` once it listens, `{ kind: "loaded" }`,
//! `{ kind: "text", id, text, language }`, `{ kind: "error", id | null, message }`.

#[cfg(target_arch = "wasm32")]
mod wasm {
    use captions::Engine;
    use js_sys::{Float32Array, Object, Reflect, Uint8Array};
    use std::cell::RefCell;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen::JsCast;
    use web_sys::{DedicatedWorkerGlobalScope, MessageEvent};

    thread_local! {
        static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    }

    fn scope() -> DedicatedWorkerGlobalScope {
        js_sys::global().unchecked_into()
    }

    fn post(fields: &[(&str, JsValue)]) {
        let message = Object::new();
        for (key, value) in fields {
            let _ = Reflect::set(&message, &JsValue::from_str(key), value);
        }
        let _ = scope().post_message(&message);
    }

    fn field(data: &JsValue, key: &str) -> JsValue {
        Reflect::get(data, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
    }

    fn on_message(data: JsValue) {
        let kind = field(&data, "kind").as_string().unwrap_or_default();
        match kind.as_str() {
            "load" => {
                let Ok(weights) = field(&data, "weights").dyn_into::<Uint8Array>() else {
                    return post(&[("kind", "error".into()), ("id", JsValue::NULL), ("message", "no model".into())]);
                };
                match Engine::load(&weights.to_vec()) {
                    Ok(engine) => {
                        ENGINE.with(|slot| *slot.borrow_mut() = Some(engine));
                        post(&[("kind", "loaded".into())]);
                    }
                    Err(err) => post(&[("kind", "error".into()), ("id", JsValue::NULL), ("message", err.to_string().into())]),
                }
            }
            "transcribe" => {
                let id = field(&data, "id");
                let Ok(samples) = field(&data, "samples").dyn_into::<Float32Array>() else {
                    return post(&[("kind", "error".into()), ("id", id), ("message", "no samples".into())]);
                };
                let language = field(&data, "language").as_string();
                let heard = ENGINE.with(|slot| match slot.borrow_mut().as_mut() {
                    Some(engine) => engine.transcribe(&samples.to_vec(), language.as_deref()),
                    None => Err(anyhow::anyhow!("no model loaded")),
                });
                match heard {
                    Ok(heard) => {
                        post(&[("kind", "text".into()), ("id", id), ("text", heard.text.into()), ("language", heard.language.into())])
                    }
                    Err(err) => post(&[("kind", "error".into()), ("id", id), ("message", err.to_string().into())]),
                }
            }
            _ => {}
        }
    }

    pub fn start() {
        console_error_panic_hook::set_once();
        let handler = Closure::<dyn FnMut(MessageEvent)>::new(|ev: MessageEvent| on_message(ev.data()));
        scope().set_onmessage(Some(handler.as_ref().unchecked_ref()));
        handler.forget();
        post(&[("kind", "started".into())]);
    }
}

fn main() {
    #[cfg(target_arch = "wasm32")]
    wasm::start();
}
