//! Waiting rooms (`&ask=1`): the invite link opens only the room's door. Its key (the link
//! key, or the password key in a password room) reads join requests and nothing else; the
//! room itself is keyed with that key *and* an admission secret that only admins can derive
//! (from the admin secret) and that an admin hands, sealed, to each person it lets in.
//!
//! So a leaked link no longer opens the room by itself: whoever holds it can ask, and an
//! admin decides. The admitted member keeps the secret in RAM (never in its link), so a
//! reload asks again; an admin link derives it and walks in.

use crate::crypto::KEY_LENGTH;
use crate::messages::admin_proof_message;
use crate::nostr::{hash_room_topic, verify_message, NostrBurnerKey};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

/// A person waiting at the door repeats its request this often (an answer can be lost, and
/// an admin may arrive later).
pub const REQUEST_EVERY_MS: u64 = 4000;
/// An admin drops a request it hasn't heard again for this long (the tab was closed).
pub const REQUEST_EXPIRES_MS: u64 = 15_000;
/// At most this many requests wait for an admin's answer; the rest are ignored until some
/// are answered or expire.
pub const MAX_WAITING: usize = 16;
/// An admin answers the same person again at most this often.
pub const ANSWER_AGAIN_MS: u64 = 3000;
/// Longest name a join request may carry (bytes); longer requests are ignored.
pub const MAX_REQUEST_NAME_BYTES: usize = 128;

/// Answers given are remembered for at most this many people (then forgotten: they ask again).
const MAX_ANSWERED: usize = 512;

/// The room's admission secret, derived from the admin secret key. The same for every admin
/// of the room, and across rekeys (which change the link key).
pub fn admission_secret(admin: &NostrBurnerKey) -> [u8; KEY_LENGTH] {
    let mut hasher = Sha256::new();
    hasher.update(b"dchat:admission-secret:");
    hasher.update(admin.secret_hex().as_bytes());
    hasher.finalize().into()
}

/// Relay topic of a waiting room's door: the topic the link (and password) alone lead to.
pub fn door_topic(room_id: &str, door_key: &[u8; KEY_LENGTH], password_room: bool) -> String {
    if password_room {
        crate::password::password_room_topic(room_id, door_key)
    } else {
        hash_room_topic(room_id)
    }
}

/// The room key of a waiting room: the door key (what the link, and the password if any,
/// give) bound to the admission secret.
pub fn admitted_room_key(door_key: &[u8; KEY_LENGTH], secret: &[u8; KEY_LENGTH]) -> [u8; KEY_LENGTH] {
    let mut hasher = Sha256::new();
    hasher.update(b"dchat:admitted-room-key:");
    hasher.update(door_key);
    hasher.update(secret);
    hasher.finalize().into()
}

/// Relay topic of a waiting room's inside. It depends on the room key, so the link alone
/// doesn't find the members' relay traffic (the door keeps the link's own topic).
pub fn admitted_room_topic(room_id: &str, room_key: &[u8; KEY_LENGTH]) -> String {
    let tag = hex::encode(Sha256::digest([b"dchat:admitted-topic:".as_slice(), room_key].concat()));
    hash_room_topic(&format!("{room_id}:{tag}"))
}

/// An admin's answer to a join request, inside `SignalPayload::JoinAnswer` (sealed to the
/// person who asked).
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JoinDecision {
    /// The admission secret (base64url) when let in; `None`: declined.
    pub secret: Option<String>,
    /// The admin key's signature over `admin_proof_message(room, answering session)`: the
    /// same proof an admin's Hello carries, so only an admin's answer counts.
    pub proof: String,
}

impl std::fmt::Debug for JoinDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinDecision").field("secret", &self.secret.as_ref().map(|_| "<secret>")).finish()
    }
}

/// What the person at the door learns from a valid answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Admitted([u8; KEY_LENGTH]),
    Declined,
}

impl JoinDecision {
    /// An answer from the admin session `identity`, holding the admin key `admin`.
    pub fn new(admin: &NostrBurnerKey, room_id: &str, identity: &str, admit: bool) -> Option<Self> {
        let proof = admin.sign_message(&admin_proof_message(room_id, identity)).ok()?;
        let secret = admit.then(|| URL_SAFE_NO_PAD.encode(admission_secret(admin)));
        Some(Self { secret, proof })
    }

    /// What this answer from session `from` means for room `room_id`, whose admin pubkey is
    /// `adm`; `None` unless an admin of that room signed for `from`.
    pub fn check(&self, adm: &str, room_id: &str, from: &str) -> Option<Admission> {
        if !verify_message(adm, &admin_proof_message(room_id, from), &self.proof) {
            return None;
        }
        match &self.secret {
            None => Some(Admission::Declined),
            Some(secret) => {
                let bytes = URL_SAFE_NO_PAD.decode(secret).ok()?;
                Some(Admission::Admitted(bytes.try_into().ok()?))
            }
        }
    }
}

/// Someone waiting at the door, as an admin's tab sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiter {
    pub pubkey: String,
    pub name: String,
    heard: u64,
}

/// What an admin's tab does with a join request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// A new person waits: show the request.
    New,
    /// Already waiting (the request is repeated while they wait).
    Known,
    /// Already let in, and the answer may have been lost: send it again.
    AnswerAgain,
    Ignored,
}

/// The requests one admin's tab holds: who waits for an answer, who was let in (answered
/// again if they still ask), who was declined (ignored from then on).
#[derive(Debug, Default)]
pub struct Door {
    waiting: Vec<Waiter>,
    admitted: HashMap<String, u64>,
    declined: HashSet<String>,
}

impl Door {
    /// `from` asks to be let in as `name` (already cleaned for display).
    pub fn request(&mut self, from: &str, name: &str, now: u64) -> Heard {
        if self.declined.contains(from) {
            return Heard::Ignored;
        }
        if let Some(answered) = self.admitted.get_mut(from) {
            if now.saturating_sub(*answered) < ANSWER_AGAIN_MS {
                return Heard::Ignored;
            }
            *answered = now;
            return Heard::AnswerAgain;
        }
        if let Some(waiter) = self.waiting.iter_mut().find(|w| w.pubkey == from) {
            waiter.heard = now;
            return Heard::Known;
        }
        if self.waiting.len() >= MAX_WAITING {
            return Heard::Ignored;
        }
        self.waiting.push(Waiter { pubkey: from.to_string(), name: name.to_string(), heard: now });
        Heard::New
    }

    /// The admin lets `pubkey` in; `false` when it isn't waiting (any more).
    pub fn admit(&mut self, pubkey: &str, now: u64) -> bool {
        if !self.take(pubkey) {
            return false;
        }
        if self.admitted.len() >= MAX_ANSWERED {
            self.admitted.clear();
        }
        self.admitted.insert(pubkey.to_string(), now);
        true
    }

    /// The admin declines `pubkey`; `false` when it isn't waiting (any more).
    pub fn decline(&mut self, pubkey: &str) -> bool {
        if !self.take(pubkey) {
            return false;
        }
        if self.declined.len() >= MAX_ANSWERED {
            self.declined.clear();
        }
        self.declined.insert(pubkey.to_string());
        true
    }

    fn take(&mut self, pubkey: &str) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|w| w.pubkey != pubkey);
        self.waiting.len() != before
    }

    /// Drop requests not heard again in time, and those of people who are in the room now
    /// (another admin let them in). Returns whether the list changed.
    pub fn prune(&mut self, now: u64, in_room: impl Fn(&str) -> bool) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|w| now.saturating_sub(w.heard) < REQUEST_EXPIRES_MS && !in_room(&w.pubkey));
        self.waiting.len() != before
    }

    /// Who waits, oldest request first.
    pub fn waiting(&self) -> &[Waiter] {
        &self.waiting
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_link_alone_does_not_open_a_waiting_room() {
        let admin = NostrBurnerKey::generate().unwrap();
        let door_key = [1u8; KEY_LENGTH];
        let secret = admission_secret(&admin);
        let key = admitted_room_key(&door_key, &secret);
        assert_ne!(key, door_key);
        assert_ne!(admitted_room_topic("room", &key), hash_room_topic("room"));
        // Another admin key, or another link key (a rotated link): another room.
        let other = NostrBurnerKey::generate().unwrap();
        assert_ne!(admitted_room_key(&door_key, &admission_secret(&other)), key);
        assert_ne!(admitted_room_key(&[2; KEY_LENGTH], &secret), key);
        // Every admin derives the same secret.
        assert_eq!(admission_secret(&NostrBurnerKey::from_secret_hex(&admin.secret_hex().to_uppercase()).unwrap()), secret);
    }

    #[test]
    fn only_an_admins_answer_counts() {
        let admin = NostrBurnerKey::generate().unwrap();
        let session = NostrBurnerKey::generate().unwrap();
        let yes = JoinDecision::new(&admin, "room", session.pubkey(), true).unwrap();
        assert_eq!(
            yes.check(admin.pubkey(), "room", session.pubkey()),
            Some(Admission::Admitted(admission_secret(&admin)))
        );
        let no = JoinDecision::new(&admin, "room", session.pubkey(), false).unwrap();
        assert_eq!(no.check(admin.pubkey(), "room", session.pubkey()), Some(Admission::Declined));

        // Replayed by another session, into another room, or signed by someone else's key.
        let other = NostrBurnerKey::generate().unwrap();
        assert_eq!(yes.check(admin.pubkey(), "room", other.pubkey()), None);
        assert_eq!(yes.check(admin.pubkey(), "room2", session.pubkey()), None);
        let forged = JoinDecision::new(&other, "room", session.pubkey(), false).unwrap();
        assert_eq!(forged.check(admin.pubkey(), "room", session.pubkey()), None);
        // A secret of the wrong size, or a short signature: refused, no panic.
        let odd = JoinDecision { secret: Some("c2hvcnQ".into()), proof: yes.proof.clone() };
        assert_eq!(odd.check(admin.pubkey(), "room", session.pubkey()), None);
        assert_eq!(JoinDecision { secret: None, proof: "ab".into() }.check(admin.pubkey(), "room", session.pubkey()), None);
        assert!(!format!("{yes:?}").contains(yes.secret.as_deref().unwrap()));
    }

    #[test]
    fn the_door_keeps_who_waits_and_remembers_answers() {
        let mut door = Door::default();
        assert_eq!(door.request("a", "Ana", 0), Heard::New);
        assert_eq!(door.request("a", "Ana", 4000), Heard::Known);
        assert_eq!(door.request("b", "Bo", 4000), Heard::New);
        assert_eq!(door.waiting().iter().map(|w| w.name.as_str()).collect::<Vec<_>>(), ["Ana", "Bo"]);

        // Let in: answered again while they still ask (the answer was lost), not too often.
        assert!(door.admit("a", 5000));
        assert!(!door.admit("a", 5000));
        assert_eq!(door.request("a", "Ana", 6000), Heard::Ignored);
        assert_eq!(door.request("a", "Ana", 5000 + ANSWER_AGAIN_MS), Heard::AnswerAgain);
        // Declined: never shown again.
        assert!(door.decline("b"));
        assert_eq!(door.request("b", "Bo", 9000), Heard::Ignored);
        assert!(door.waiting().is_empty());
        assert!(!door.decline("nobody"));
    }

    #[test]
    fn requests_expire_and_the_list_is_bounded() {
        let mut door = Door::default();
        door.request("a", "Ana", 0);
        door.request("b", "Bo", 10_000);
        door.request("c", "Cy", 10_000);
        // Ana's tab was closed; Cy got in through another admin.
        assert!(door.prune(REQUEST_EXPIRES_MS, |pk| pk == "c"));
        assert_eq!(door.waiting().len(), 1);
        assert_eq!(door.waiting()[0].pubkey, "b");
        assert!(!door.prune(REQUEST_EXPIRES_MS, |_| false));

        for i in 0..MAX_WAITING + 5 {
            door.request(&format!("k{i}"), "x", 20_000);
        }
        assert_eq!(door.waiting().len(), MAX_WAITING);
        assert_eq!(door.request("late", "x", 20_000), Heard::Ignored);
    }

    #[test]
    fn the_door_is_where_the_link_leads() {
        assert_eq!(door_topic("room", &[1; KEY_LENGTH], false), hash_room_topic("room"));
        assert_eq!(door_topic("room", &[1; KEY_LENGTH], true), crate::password::password_room_topic("room", &[1; KEY_LENGTH]));
    }
}
