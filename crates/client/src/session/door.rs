//! The door of a waiting room, as an admin (`protocol::admission`): while this session
//! holds the admin key, it listens on the door's relay topic (where the invite link leads)
//! for join requests, shows each one to the admin, and answers with the admin's click:
//! the admission secret sealed to that person's session key, or a refusal. Both carry the
//! admin key's proof for this session, so nobody else's answer counts.
//!
//! Nothing is ever answered without that click, except an answer repeated to someone this
//! admin already let in (it may have been lost on the way).

use super::{clean_remote_name, RoomSession};
use crate::names::pubkey_tag;
use crate::nostr_pool::{NostrRelayPool, PoolEvents};
use crate::state::JoinRequestUi;
use leptos::prelude::*;
use protocol::admission::{door_topic, Heard, JoinDecision, MAX_REQUEST_NAME_BYTES};
use protocol::SignalPayload;

impl RoomSession {
    /// A waiting room: the invite link only lets people ask.
    pub fn asks_to_join(&self) -> bool {
        self.inner.door_key.is_some()
    }

    /// Open the door's relay pool while we are an admin here, close it otherwise; forget
    /// requests that went silent or whose author is in the room now.
    pub(super) fn door_tick(&self) {
        let Some(door_key) = self.inner.door_key else {
            return;
        };
        let wanted = !self.inner.closed.get()
            && !self.inner.rekeying.get()
            && !self.is_wiped()
            && self.inner.admin_key.borrow().is_some();
        let open = self.inner.door_pool.borrow().is_some();
        match (wanted, open) {
            (true, false) => self.open_door(door_key),
            (false, true) => self.close_door(),
            _ => {}
        }
        let now = js_sys::Date::now() as u64;
        let present = self.inner.present.borrow();
        let changed = self.inner.door.borrow_mut().prune(now, |pk| present.contains(pk));
        drop(present);
        if changed {
            self.refresh_join_requests();
        }
    }

    fn open_door(&self, door_key: [u8; protocol::KEY_LENGTH]) {
        let inner = &self.inner;
        let topic = door_topic(&inner.room_id, &door_key, inner.params.password_salt.is_some());
        let events = PoolEvents {
            on_signal: {
                let s = self.clone();
                Box::new(move |from, signal| {
                    if let SignalPayload::JoinRequest { name } = signal {
                        s.on_join_request(&from, &name);
                    }
                })
            },
            // Versions are reported on the room's own topic; someone at the door on another
            // version sees ours in every answer we can't give.
            on_other_version: Box::new(|_, _| {}),
            on_relay_connected: Box::new(|_| {}),
        };
        match NostrRelayPool::new(topic, door_key, inner.identity.clone(), inner.relay_urls.clone(), events, false) {
            Ok(pool) => {
                log::info!("Listening at the room's door for join requests");
                *inner.door_pool.borrow_mut() = Some(pool);
            }
            Err(err) => log::error!("Cannot open the door's relay pool: {err}"),
        }
    }

    /// Stop listening at the door (we left, the room moved, or we are no admin).
    pub(super) fn close_door(&self) {
        if let Some(pool) = self.inner.door_pool.borrow_mut().take() {
            pool.close();
        }
        if !self.inner.door.borrow().waiting().is_empty() {
            *self.inner.door.borrow_mut() = Default::default();
            self.refresh_join_requests();
        }
    }

    fn on_join_request(&self, from: &str, name: &str) {
        if self.inner.closed.get() || self.frozen() || name.len() > MAX_REQUEST_NAME_BYTES {
            return;
        }
        // Already inside (their request crossed our answer).
        if self.inner.present.borrow().contains(from) {
            return;
        }
        let name = clean_remote_name(name, from);
        let heard = self.inner.door.borrow_mut().request(from, &name, js_sys::Date::now() as u64);
        match heard {
            Heard::New => {
                log::info!("{} asks to join", pubkey_tag(from));
                self.refresh_join_requests();
            }
            Heard::AnswerAgain => self.answer_join(from, true),
            Heard::Known | Heard::Ignored => {}
        }
    }

    /// The admin's click: let `pubkey` in.
    pub fn admit(&self, pubkey: &str) {
        if self.inner.door.borrow_mut().admit(pubkey, js_sys::Date::now() as u64) {
            self.answer_join(pubkey, true);
            self.refresh_join_requests();
        }
    }

    /// The admin's click: decline `pubkey`, whose later requests are ignored.
    pub fn decline_join(&self, pubkey: &str) {
        if self.inner.door.borrow_mut().decline(pubkey) {
            self.answer_join(pubkey, false);
            self.refresh_join_requests();
        }
    }

    fn answer_join(&self, to: &str, admit: bool) {
        let admin = self.inner.admin_key.borrow().clone();
        let pool = self.inner.door_pool.borrow().clone();
        let (Some(admin), Some(pool)) = (admin, pool) else {
            return;
        };
        let Some(decision) = JoinDecision::new(&admin, &self.inner.room_id, &self.inner.me, admit) else {
            return;
        };
        pool.broadcast_signal(&SignalPayload::JoinAnswer { to: to.to_string(), decision });
    }

    fn refresh_join_requests(&self) {
        let requests = self
            .inner
            .door
            .borrow()
            .waiting()
            .iter()
            .map(|w| JoinRequestUi { pubkey: w.pubkey.clone(), name: w.name.clone(), tag: pubkey_tag(&w.pubkey) })
            .collect();
        self.inner.signals.join_requests.set(requests);
    }
}
