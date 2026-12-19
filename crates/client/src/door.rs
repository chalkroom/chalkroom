//! Waiting at a waiting room's door (`protocol::admission`): the person opened an invite
//! link that only lets them ask. This tab repeats its request on the door's relay topic
//! until an admin of the room answers; the answer is sealed to this tab's session key and
//! counts only with the admin key's proof. Nothing is stored: a reload asks again.

use crate::nostr_pool::{protocol_version, NostrRelayPool, PoolEvents};
use protocol::admission::{door_topic, Admission, REQUEST_EVERY_MS};
use protocol::{NostrBurnerKey, SignalPayload, KEY_LENGTH};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub enum DoorEvent {
    /// An admin let us in: the room's admission secret.
    Admitted([u8; KEY_LENGTH]),
    Declined,
    /// Someone at the door runs a newer build: this tab must reload to be understood.
    NewerVersion,
}

/// A request in progress; `close` (or leaving the page) ends it.
#[derive(Clone)]
pub struct Waiting {
    pool: Rc<NostrRelayPool>,
    done: Rc<Cell<bool>>,
}

impl Waiting {
    pub fn close(&self) {
        self.done.set(true);
        self.pool.close();
    }
}

/// What `wait` needs to know about the room.
pub struct DoorRoom {
    pub room_id: String,
    /// The link key, or the password key in a password room.
    pub door_key: [u8; KEY_LENGTH],
    pub password_room: bool,
    /// The room's admin pubkey: only its holder's answer counts.
    pub adm: String,
    pub relays: Vec<String>,
}

/// Ask the room's admins to let `identity` in as `name`, until one answers.
pub fn wait(
    room: DoorRoom,
    identity: Rc<NostrBurnerKey>,
    name: String,
    on_event: impl Fn(DoorEvent) + 'static,
) -> Result<Waiting, String> {
    let topic = door_topic(&room.room_id, &room.door_key, room.password_room);
    let done = Rc::new(Cell::new(false));
    let on_event = Rc::new(on_event);
    let request = SignalPayload::JoinRequest { name };
    let handle: Rc<RefCell<Option<Rc<NostrRelayPool>>>> = Rc::new(RefCell::new(None));
    let events = PoolEvents {
        on_signal: {
            let (done, on_event) = (done.clone(), on_event.clone());
            let (adm, room_id) = (room.adm, room.room_id);
            Box::new(move |from, signal| {
                let SignalPayload::JoinAnswer { decision, .. } = signal else {
                    return;
                };
                if done.get() {
                    return;
                }
                match decision.check(&adm, &room_id, &from) {
                    Some(Admission::Admitted(secret)) => {
                        done.set(true);
                        on_event(DoorEvent::Admitted(secret));
                    }
                    Some(Admission::Declined) => {
                        done.set(true);
                        on_event(DoorEvent::Declined);
                    }
                    None => log::warn!("Ignoring an answer at the door that no admin signed"),
                }
            })
        },
        on_other_version: {
            let on_event = on_event.clone();
            Box::new(move |_, version| {
                if version > protocol_version() {
                    on_event(DoorEvent::NewerVersion);
                }
            })
        },
        // Ask as soon as a relay is there, without waiting for the next round.
        on_relay_connected: {
            let (handle, request, done) = (handle.clone(), request.clone(), done.clone());
            Box::new(move |count| {
                if count > 0 && !done.get() {
                    if let Some(pool) = handle.borrow().as_ref() {
                        pool.broadcast_signal(&request);
                    }
                }
            })
        },
    };
    let pool = NostrRelayPool::new(topic, room.door_key, identity, room.relays, events, false)?;
    *handle.borrow_mut() = Some(pool.clone());
    let waiting = Waiting { pool: pool.clone(), done: done.clone() };
    wasm_bindgen_futures::spawn_local(async move {
        loop {
            crate::media::sleep_ms(REQUEST_EVERY_MS as i32).await;
            if done.get() {
                // Answered: the door's connections are no longer needed.
                pool.close();
                handle.borrow_mut().take();
                return;
            }
            pool.broadcast_signal(&request);
        }
    });
    Ok(waiting)
}
