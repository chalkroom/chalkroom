//! Which route each link took (straight, or through a TURN relay), shown in the member list
//! and the mesh map, and the retry for a direct route on links that came up relayed in a
//! room that doesn't hide addresses. Local only: nothing here is on the wire.

use super::RoomSession;
use crate::mesh::PeerLink;
use crate::names::pubkey_tag;
use protocol::route::{DirectRetry, Route};
use std::rc::Rc;

/// How often each open link's route is read from its connection's statistics.
const ROUTE_PROBE_MS: f64 = 5_000.0;

impl RoomSession {
    /// Measure every open link's route, at most once per `ROUTE_PROBE_MS`.
    pub(super) fn route_tick(&self) {
        let now = js_sys::Date::now();
        if now < self.inner.route_probe_at.get() {
            return;
        }
        self.inner.route_probe_at.set(now + ROUTE_PROBE_MS);
        let links: Vec<Rc<PeerLink>> = self.inner.links.borrow().values().filter(|l| l.is_open()).cloned().collect();
        self.inner.route_retries.borrow_mut().retain(|id, _| links.iter().any(|l| l.id == *id));
        for link in links {
            let s = self.clone();
            wasm_bindgen_futures::spawn_local(async move {
                if let Some(route) = link.measure_route().await {
                    s.on_route(&link, route);
                }
            });
        }
    }

    /// A link's route as just measured: show a change, and on a relayed link we dialed, in a
    /// room where this member's addresses aren't hidden, restart ICE when a try is due. Never
    /// while a file is going over that link (a restart is harmless, a transfer needs no risk).
    fn on_route(&self, link: &Rc<PeerLink>, route: Route) {
        let current = self.inner.links.borrow().get(&link.remote).is_some_and(|l| l.id == link.id);
        if self.inner.closed.get() || !current {
            return;
        }
        if link.set_route(route) {
            log::info!(
                "Link to {} runs {}",
                pubkey_tag(&link.remote),
                if route == Route::Relayed { "through a relay server" } else { "directly" }
            );
            self.recompute();
        }
        let now = js_sys::Date::now();
        let first = self.inner.route_first_retry_ms.get();
        let mut retries = self.inner.route_retries.borrow_mut();
        let retry = retries.entry(link.id).or_insert_with(|| DirectRetry::new(first));
        retry.observe(route, now);
        // Only the side that dialed (the lower pubkey) restarts, so the two never collide.
        if self.inner.relay_only.get() || self.inner.me.as_str() > link.remote.as_str() || !retry.due(now) {
            return;
        }
        if self.uploading_to(&link.remote) || self.downloading_from(&link.remote) {
            return;
        }
        if link.restart_ice() {
            retry.tried(now);
            log::info!("Link to {} runs through a relay server: trying for a direct route (try {})", pubkey_tag(&link.remote), retry.tries());
        }
    }

    /// The network may have changed (back from a pause, online again): relayed links get
    /// their tries back.
    pub(super) fn reset_route_retries(&self) {
        self.inner.route_retries.borrow_mut().clear();
        self.inner.route_probe_at.set(0.0);
    }

    /// Test hook: each open link's route and how often a direct route was tried.
    #[cfg(feature = "e2e-hooks")]
    pub(super) fn route_state(&self) -> wasm_bindgen::JsValue {
        let out = js_sys::Array::new();
        let retries = self.inner.route_retries.borrow();
        for link in self.inner.links.borrow().values().filter(|l| l.is_open()) {
            let entry = js_sys::Object::new();
            let route = match link.route() {
                Some(Route::Relayed) => "relayed",
                Some(Route::Direct) => "direct",
                None => "unknown",
            };
            let _ = js_sys::Reflect::set(&entry, &"pubkey".into(), &link.remote.as_str().into());
            let _ = js_sys::Reflect::set(&entry, &"route".into(), &route.into());
            let _ = js_sys::Reflect::set(&entry, &"tries".into(), &retries.get(&link.id).map_or(0, |r| r.tries()).into());
            out.push(&entry);
        }
        out.into()
    }

    /// Test hook: stop hiding this member's addresses, from each link's next ICE restart on.
    #[cfg(feature = "e2e-hooks")]
    pub(super) fn allow_direct_routes(&self) {
        self.inner.relay_only.set(false);
        for link in self.inner.links.borrow().values() {
            link.allow_direct_routes();
        }
    }
}
