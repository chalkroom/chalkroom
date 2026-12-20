//! Forwarded services: a member lets others use a TCP service that runs on their computer
//! or network (a web UI on some port) through chalkroom. Both ends run `chalkroom-host`: the
//! sharer's connects to the service, the viewer's listens on `127.0.0.1` for the viewer's
//! own browser or client. In between, each TCP connection is a *stream* of frames carried
//! over the two members' direct link (the `tunnel` data channel, sealed with the room key)
//! and never relayed.
//!
//! This module holds what both sides and both apps must agree on: the frame layout, the
//! sealed packet, the limits, and who may use a service (`ServiceBoard`: nothing without
//! the sharer's click, unless the sharer opened that service to the room). Part of the
//! wire fingerprints (`version.rs`, `agent.rs`).

use crate::crypto::{KEY_LENGTH, NONCE_LENGTH};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Label of the data channel on each main link that carries tunnel packets.
pub const TUNNEL_LABEL: &str = "tunnel";
/// Services one member may share at once, and members allowed on each.
pub const MAX_SERVICES: usize = 4;
pub const MAX_SERVICE_USERS: usize = 8;
/// TCP connections one member may hold open to one service.
pub const MAX_STREAMS: usize = 64;
/// Bytes a stream's sender may have in flight before the receiver confirms them
/// (`FrameKind::Window`), and the most data in one frame.
pub const STREAM_WINDOW: u32 = 128 * 1024;
pub const MAX_PAYLOAD: usize = 12 * 1024;
/// A member allowed on a service who has had no stream open for this long gives the place back.
pub const SERVICE_IDLE_MS: u64 = 10 * 60 * 1000;
pub const MAX_LABEL_CHARS: usize = 32;
/// Set on a room frame's service byte when it travels from the sharer's side to the viewer's:
/// two members may use each other's services over the same channel.
const TO_VIEWER: u8 = 0x80;

const TAG_LEN: usize = 16;
const SEAL_HEADER: usize = 4 + NONCE_LENGTH;
const AAD_DOMAIN: &[u8] = b"dchat:tunnel:v1";

/// What a sharer tells the room about one service: never its address.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServiceInfo {
    pub id: u8,
    pub label: String,
    /// Open to the room: any member gets in on request. Otherwise the sharer answers each.
    pub open: bool,
    /// Members allowed right now.
    pub users: Vec<String>,
}

/// Whether a `ServiceStatus` holds what one may: few services, distinct ids, clean labels.
pub fn valid_services(services: &[ServiceInfo]) -> bool {
    let ids: HashSet<u8> = services.iter().map(|s| s.id).collect();
    services.len() <= MAX_SERVICES
        && ids.len() == services.len()
        && services.iter().all(|s| s.id < TO_VIEWER)
        && services.iter().all(|s| {
            !s.label.is_empty()
                && s.label == clean_label(&s.label)
                && s.users.len() <= MAX_SERVICE_USERS
                && s.users.iter().all(|u| u.len() <= 64)
        })
}

/// A label as shown to the room: one line, no control characters, at most `MAX_LABEL_CHARS`.
pub fn clean_label(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().filter(|c| !c.is_control()).take(MAX_LABEL_CHARS).collect()
}

/// The `host:port` of a service from what its sharer typed into their own tab: `host:port`,
/// or a pasted web address (`http://127.0.0.1:8188/x`: the scheme gives the port when none is
/// written, the path is dropped). `None` when it isn't one. The app checks it the same way
/// before it connects anywhere.
pub fn target_from_input(input: &str) -> Option<String> {
    let input = input.trim();
    let (default_port, rest) = match input.split_once("://") {
        Some((scheme, rest)) => match scheme.to_ascii_lowercase().as_str() {
            "http" | "ws" => (Some(80u16), rest),
            "https" | "wss" => (Some(443), rest),
            _ => return None,
        },
        None => (None, input),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // An IPv6 host is in brackets; its colons are not the port's.
    let (host, port) = match authority.strip_prefix('[') {
        Some(v6) => {
            let (inner, after) = v6.split_once(']')?;
            let inner_ok = !inner.is_empty() && inner.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
            if !inner_ok {
                return None;
            }
            (format!("[{inner}]"), after.strip_prefix(':'))
        }
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), Some(port)),
            None => (authority.to_string(), None),
        },
    };
    let host_ok = host.starts_with('[')
        || (!host.is_empty() && host.len() <= 253 && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'));
    let port = match port {
        Some(port) => port.parse::<u16>().ok().filter(|p| *p > 0)?,
        None => default_port?,
    };
    host_ok.then(|| format!("{}:{port}", host.to_ascii_lowercase()))
}

/// Why a member is not (or no longer) allowed on a service.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum ServiceEnd {
    Denied,
    Revoked,
    Full,
    Blocked,
    /// The sharer stopped sharing it (or its app is gone).
    Stopped,
    Idle,
}

// ---- Frames ----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// From the viewer's side: a new connection; the sharer's side connects to the service.
    Open = 1,
    Data = 2,
    /// Either side: the connection ended (or could not be made).
    Close = 3,
    /// The receiver took this many more bytes (u32): the sender may send as many again.
    Window = 4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub stream: u32,
    pub kind: FrameKind,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn open(stream: u32) -> Self {
        Self { stream, kind: FrameKind::Open, payload: Vec::new() }
    }

    pub fn close(stream: u32) -> Self {
        Self { stream, kind: FrameKind::Close, payload: Vec::new() }
    }

    pub fn data(stream: u32, bytes: &[u8]) -> Self {
        Self { stream, kind: FrameKind::Data, payload: bytes.to_vec() }
    }

    pub fn window(stream: u32, credit: u32) -> Self {
        Self { stream, kind: FrameKind::Window, payload: credit.to_be_bytes().to_vec() }
    }

    /// The credit of a `Window` frame.
    pub fn credit(&self) -> Option<u32> {
        (self.kind == FrameKind::Window).then(|| u32::from_be_bytes(self.payload[..4].try_into().expect("length checked")))
    }

    /// `[stream u32][kind][payload]`.
    fn encode_into(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.stream.to_be_bytes());
        out.push(self.kind as u8);
        out.extend_from_slice(&self.payload);
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let (head, payload) = bytes.split_at_checked(5)?;
        let stream = u32::from_be_bytes(head[..4].try_into().ok()?);
        let kind = match head[4] {
            1 => FrameKind::Open,
            2 => FrameKind::Data,
            3 => FrameKind::Close,
            4 => FrameKind::Window,
            _ => return None,
        };
        let ok = match kind {
            FrameKind::Open | FrameKind::Close => payload.is_empty(),
            FrameKind::Data => !payload.is_empty() && payload.len() <= MAX_PAYLOAD,
            FrameKind::Window => payload.len() == 4,
        };
        ok.then(|| Self { stream, kind, payload: payload.to_vec() })
    }

    /// Between two members: `[service][frame]`, before sealing. `to_viewer`: from the
    /// member who shares `service` (otherwise from the one using it).
    pub fn encode_room(&self, service: u8, to_viewer: bool) -> Vec<u8> {
        let mut out = Vec::with_capacity(6 + self.payload.len());
        out.push(if to_viewer { service | TO_VIEWER } else { service & !TO_VIEWER });
        self.encode_into(&mut out);
        out
    }

    /// `(service, to_viewer, frame)`.
    pub fn decode_room(bytes: &[u8]) -> Option<(u8, bool, Self)> {
        let (service, rest) = bytes.split_first()?;
        Some((*service & !TO_VIEWER, *service & TO_VIEWER != 0, Self::decode(rest)?))
    }

    /// Between a tab and its chalkroom-host (a binary WebSocket message): `[chan u32][frame]`.
    /// The tab picks `chan` when it asks the app to forward or listen.
    pub fn encode_agent(&self, chan: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(9 + self.payload.len());
        out.extend_from_slice(&chan.to_be_bytes());
        self.encode_into(&mut out);
        out
    }

    pub fn decode_agent(bytes: &[u8]) -> Option<(u32, Self)> {
        let (chan, rest) = bytes.split_at_checked(4)?;
        Some((u32::from_be_bytes(chan.try_into().ok()?), Self::decode(rest)?))
    }
}

fn packet_aad(seq: u32, from: &str, to: &str) -> Vec<u8> {
    let mut aad = AAD_DOMAIN.to_vec();
    aad.extend_from_slice(&seq.to_be_bytes());
    for id in [from, to] {
        aad.push(id.len().min(255) as u8);
        aad.extend_from_slice(id.as_bytes());
    }
    aad
}

/// `[seq u32][nonce 12][ciphertext + tag]`: a room frame from member `from` to member `to`.
/// `seq` counts the packets `from` sent `to` on this link's tunnel channel.
pub fn seal_frame(
    key: &[u8; KEY_LENGTH],
    from: &str,
    to: &str,
    seq: u32,
    service: u8,
    to_viewer: bool,
    frame: &Frame,
) -> Option<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LENGTH];
    rand::rng().fill_bytes(&mut nonce);
    let aad = packet_aad(seq, from, to);
    let ciphertext = ChaCha20Poly1305::new(key.into())
        .encrypt((&nonce).into(), Payload { msg: &frame.encode_room(service, to_viewer), aad: &aad })
        .ok()?;
    let mut packet = Vec::with_capacity(SEAL_HEADER + ciphertext.len());
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(&nonce);
    packet.extend_from_slice(&ciphertext);
    Some(packet)
}

/// Open a packet `from` sent `to`. `expected_seq`: the channel is ordered and reliable, so
/// anything else is a replay or a packet from another link.
pub fn open_frame(
    key: &[u8; KEY_LENGTH],
    from: &str,
    to: &str,
    expected_seq: u32,
    packet: &[u8],
) -> Option<(u8, bool, Frame)> {
    if packet.len() < SEAL_HEADER + TAG_LEN + 6 || packet.len() > SEAL_HEADER + TAG_LEN + 6 + MAX_PAYLOAD {
        return None;
    }
    let seq = u32::from_be_bytes(packet[..4].try_into().ok()?);
    if seq != expected_seq {
        return None;
    }
    let nonce = <&Nonce>::try_from(&packet[4..SEAL_HEADER]).ok()?;
    let aad = packet_aad(seq, from, to);
    let plaintext = ChaCha20Poly1305::new(key.into()).decrypt(nonce, Payload { msg: &packet[SEAL_HEADER..], aad: &aad }).ok()?;
    Frame::decode_room(&plaintext)
}

/// The streams one member holds open on one service, as a tab in the middle sees them: it
/// passes frames on only for streams that were opened, and never more than `MAX_STREAMS`.
#[derive(Debug, Default)]
pub struct StreamSet {
    open: HashSet<u32>,
}

impl StreamSet {
    /// Whether `frame`, coming from the side that opens streams, goes on. A refused `Open`
    /// should be answered with a `Close`.
    pub fn from_opener(&mut self, frame: &Frame) -> bool {
        match frame.kind {
            FrameKind::Open => self.open.len() < MAX_STREAMS && self.open.insert(frame.stream),
            FrameKind::Close => self.open.remove(&frame.stream),
            FrameKind::Data | FrameKind::Window => self.open.contains(&frame.stream),
        }
    }

    /// Whether `frame`, coming from the side that answers, goes on (it never opens).
    pub fn from_answerer(&mut self, frame: &Frame) -> bool {
        match frame.kind {
            FrameKind::Open => false,
            FrameKind::Close => self.open.remove(&frame.stream),
            FrameKind::Data | FrameKind::Window => self.open.contains(&frame.stream),
        }
    }

    pub fn len(&self) -> usize {
        self.open.len()
    }

    pub fn is_empty(&self) -> bool {
        self.open.is_empty()
    }

    /// Forget every stream; returns them, to close each on the other side.
    pub fn drain(&mut self) -> Vec<u32> {
        self.open.drain().collect()
    }
}

// ---- Who may use a service ---------------------------------------------------------------

/// What the sharer's tab answers to a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// Allowed (now, or already).
    Granted,
    /// Waits for the sharer's click.
    Waiting,
    Refused(ServiceEnd),
}

#[derive(Debug, Clone, Default)]
struct Service {
    label: String,
    open: bool,
    /// Allowed members, and when each last had a stream open.
    users: Vec<(String, u64)>,
    waiting: Vec<String>,
}

/// The sharer's side: the services it shares, who is allowed on each, who asked, and who
/// is blocked from all of them. Nothing here grants by itself except a service the sharer
/// opened to the room.
#[derive(Debug, Clone, Default)]
pub struct ServiceBoard {
    services: BTreeMap<u8, Service>,
    blocked: HashSet<String>,
}

impl ServiceBoard {
    /// Start sharing service `id` (ask-first unless `open`). `false`: too many, or shared already.
    pub fn share(&mut self, id: u8, label: &str, open: bool) -> bool {
        if self.services.len() >= MAX_SERVICES || self.services.contains_key(&id) {
            return false;
        }
        self.services.insert(id, Service { label: clean_label(label), open, ..Default::default() });
        true
    }

    /// Stop sharing `id`; returns everyone who was allowed or waiting.
    pub fn stop(&mut self, id: u8) -> Vec<String> {
        let Some(service) = self.services.remove(&id) else {
            return Vec::new();
        };
        service.users.into_iter().map(|(who, _)| who).chain(service.waiting).collect()
    }

    /// Stop sharing everything; returns `(service, member)` for everyone allowed or waiting.
    pub fn stop_all(&mut self) -> Vec<(u8, String)> {
        let ids: Vec<u8> = self.services.keys().copied().collect();
        ids.into_iter().flat_map(|id| self.stop(id).into_iter().map(move |who| (id, who))).collect()
    }

    pub fn is_shared(&self, id: u8) -> bool {
        self.services.contains_key(&id)
    }

    pub fn is_empty(&self) -> bool {
        self.services.is_empty()
    }

    pub fn allowed(&self, id: u8, who: &str) -> bool {
        self.services.get(&id).is_some_and(|s| s.users.iter().any(|(u, _)| u == who))
    }

    pub fn is_blocked(&self, who: &str) -> bool {
        self.blocked.contains(who)
    }

    /// `who` asks for service `id`.
    pub fn request(&mut self, id: u8, who: &str, now: u64) -> Ask {
        let blocked = self.blocked.contains(who);
        let Some(service) = self.services.get_mut(&id) else {
            return Ask::Refused(ServiceEnd::Stopped);
        };
        if blocked {
            return Ask::Refused(ServiceEnd::Blocked);
        }
        if service.users.iter().any(|(u, _)| u == who) {
            return Ask::Granted;
        }
        if service.users.len() >= MAX_SERVICE_USERS {
            return Ask::Refused(ServiceEnd::Full);
        }
        if service.open {
            service.users.push((who.to_string(), now));
            return Ask::Granted;
        }
        if !service.waiting.iter().any(|w| w == who) {
            service.waiting.push(who.to_string());
        }
        Ask::Waiting
    }

    /// The sharer clicked Allow. `Err(Full)` when the service has no place left.
    pub fn allow(&mut self, id: u8, who: &str, now: u64) -> Result<(), ServiceEnd> {
        let service = self.services.get_mut(&id).ok_or(ServiceEnd::Stopped)?;
        let Some(at) = service.waiting.iter().position(|w| w == who) else {
            return Err(ServiceEnd::Denied);
        };
        if service.users.len() >= MAX_SERVICE_USERS {
            return Err(ServiceEnd::Full);
        }
        service.waiting.remove(at);
        service.users.push((who.to_string(), now));
        Ok(())
    }

    /// Take `who` off service `id`, allowed or waiting (deny, revoke, release, idle).
    /// `true` when there was something to take.
    pub fn remove(&mut self, id: u8, who: &str) -> bool {
        let Some(service) = self.services.get_mut(&id) else {
            return false;
        };
        let before = service.users.len() + service.waiting.len();
        service.users.retain(|(u, _)| u != who);
        service.waiting.retain(|w| w != who);
        before != service.users.len() + service.waiting.len()
    }

    /// `who` is gone from every service (link lost, left, blocked); returns the services
    /// they were allowed on or waiting for.
    pub fn remove_member(&mut self, who: &str) -> Vec<u8> {
        let ids: Vec<u8> = self.services.keys().copied().collect();
        ids.into_iter().filter(|id| self.remove(*id, who)).collect()
    }

    /// Block `who` from everything until unblocked; returns what they lose now.
    pub fn block(&mut self, who: &str) -> Vec<u8> {
        self.blocked.insert(who.to_string());
        self.remove_member(who)
    }

    pub fn unblock(&mut self, who: &str) {
        self.blocked.remove(who);
    }

    /// Switch `id` between open and ask-first. Members already allowed stay. Opening lets
    /// in those who were waiting, while there is room: they are returned.
    pub fn set_open(&mut self, id: u8, open: bool, now: u64) -> Vec<String> {
        let Some(service) = self.services.get_mut(&id) else {
            return Vec::new();
        };
        service.open = open;
        let mut let_in = Vec::new();
        while open && !service.waiting.is_empty() && service.users.len() < MAX_SERVICE_USERS {
            let who = service.waiting.remove(0);
            service.users.push((who.clone(), now));
            let_in.push(who);
        }
        let_in
    }

    /// `who` has a stream open on `id` right now.
    pub fn touch(&mut self, id: u8, who: &str, now: u64) {
        if let Some(user) = self.services.get_mut(&id).and_then(|s| s.users.iter_mut().find(|(u, _)| u == who)) {
            user.1 = now;
        }
    }

    /// Members whose place lapsed (`SERVICE_IDLE_MS` without a stream): removed and returned.
    pub fn expire_idle(&mut self, now: u64) -> Vec<(u8, String)> {
        let mut expired = Vec::new();
        for (id, service) in &mut self.services {
            service.users.retain(|(who, last)| {
                let idle = now.saturating_sub(*last) >= SERVICE_IDLE_MS;
                if idle {
                    expired.push((*id, who.clone()));
                }
                !idle
            });
        }
        expired
    }

    /// What the room is told.
    pub fn status(&self) -> Vec<ServiceInfo> {
        self.services
            .iter()
            .map(|(id, s)| ServiceInfo { id: *id, label: s.label.clone(), open: s.open, users: s.users.iter().map(|(u, _)| u.clone()).collect() })
            .collect()
    }

    /// Requests waiting for the sharer's answer: `(service, member)`.
    pub fn waiting(&self) -> Vec<(u8, String)> {
        self.services.iter().flat_map(|(id, s)| s.waiting.iter().map(|w| (*id, w.clone()))).collect()
    }

    pub fn blocked(&self) -> Vec<String> {
        let mut blocked: Vec<String> = self.blocked.iter().cloned().collect();
        blocked.sort();
        blocked
    }
}

/// Flow control for one direction of a stream, on the sending side: how much may still be
/// sent before the receiver confirms more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SendCredit(u32);

impl Default for SendCredit {
    fn default() -> Self {
        Self(STREAM_WINDOW)
    }
}

impl SendCredit {
    /// How many of `wanted` bytes may go now (also capped to one frame).
    pub fn take(&mut self, wanted: usize) -> usize {
        let n = wanted.min(MAX_PAYLOAD).min(self.0 as usize);
        self.0 -= n as u32;
        n
    }

    /// The receiver confirmed `credit` more bytes. `false`: more than was ever sent (a
    /// broken or hostile peer): the stream should end.
    pub fn add(&mut self, credit: u32) -> bool {
        match self.0.checked_add(credit) {
            Some(total) if total <= STREAM_WINDOW => {
                self.0 = total;
                true
            }
            _ => false,
        }
    }

    pub fn available(&self) -> u32 {
        self.0
    }
}

/// The receiving side of the same: bytes taken in and not yet confirmed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReceiveWindow {
    /// Received and not yet handed on (written to the socket).
    held: u32,
    /// Handed on and not yet confirmed to the sender.
    unconfirmed: u32,
}

impl ReceiveWindow {
    /// `len` bytes arrived. `false`: the sender overran the window; the stream should end.
    pub fn received(&mut self, len: usize) -> bool {
        let total = self.held as u64 + self.unconfirmed as u64 + len as u64;
        if total > STREAM_WINDOW as u64 {
            return false;
        }
        self.held += len as u32;
        true
    }

    /// `len` bytes were handed on; returns the credit to confirm now, if it is worth a
    /// frame (a quarter of the window, so confirmations stay rare).
    pub fn delivered(&mut self, len: usize) -> Option<u32> {
        let len = (len as u32).min(self.held);
        self.held -= len;
        self.unconfirmed += len;
        (self.unconfirmed >= STREAM_WINDOW / 4).then(|| std::mem::take(&mut self.unconfirmed))
    }
}

/// Which local chan a tab uses with its app for each `(member, service)`.
#[derive(Debug, Default)]
pub struct Chans {
    next: u32,
    by_peer: HashMap<(String, u8), u32>,
    by_chan: HashMap<u32, (String, u8)>,
}

impl Chans {
    /// The chan for `(who, service)`, made if needed; `true` when it is new.
    pub fn open(&mut self, who: &str, service: u8) -> (u32, bool) {
        if let Some(chan) = self.by_peer.get(&(who.to_string(), service)) {
            return (*chan, false);
        }
        self.next += 1;
        let chan = self.next;
        self.by_peer.insert((who.to_string(), service), chan);
        self.by_chan.insert(chan, (who.to_string(), service));
        (chan, true)
    }

    pub fn chan(&self, who: &str, service: u8) -> Option<u32> {
        self.by_peer.get(&(who.to_string(), service)).copied()
    }

    pub fn peer(&self, chan: u32) -> Option<(&str, u8)> {
        self.by_chan.get(&chan).map(|(who, service)| (who.as_str(), *service))
    }

    pub fn close(&mut self, who: &str, service: u8) -> Option<u32> {
        let chan = self.by_peer.remove(&(who.to_string(), service))?;
        self.by_chan.remove(&chan);
        Some(chan)
    }

    /// Close everything; returns the chans.
    pub fn clear(&mut self) -> Vec<u32> {
        self.by_peer.clear();
        self.by_chan.drain().map(|(chan, _)| chan).collect()
    }

    pub fn chans_of(&self, who: &str) -> Vec<(u8, u32)> {
        self.by_peer.iter().filter(|((w, _), _)| w == who).map(|((_, service), chan)| (*service, *chan)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_targets_from_what_people_type() {
        assert_eq!(target_from_input(" 127.0.0.1:8188 ").as_deref(), Some("127.0.0.1:8188"));
        assert_eq!(target_from_input("http://127.0.0.1:8188/queue?x=1#y").as_deref(), Some("127.0.0.1:8188"));
        assert_eq!(target_from_input("https://NAS.local").as_deref(), Some("nas.local:443"));
        assert_eq!(target_from_input("http://printer/").as_deref(), Some("printer:80"));
        assert_eq!(target_from_input("[::1]:8080").as_deref(), Some("[::1]:8080"));
        assert_eq!(target_from_input("http://[fe80::1]/").as_deref(), Some("[fe80::1]:80"));
        // What the app is sent is what this returned: checking it again changes nothing.
        assert_eq!(target_from_input("nas.local:443").as_deref(), Some("nas.local:443"));
        for bad in ["", "localhost", "host:0", "host:99999", "a b:80", "ftp://host:21", "user@host:80", "host:", ":80", "[::1", "[x]:80", "a,b:80"] {
            assert_eq!(target_from_input(bad), None, "{bad}");
        }
    }

    #[test]
    fn test_frames_round_trip_and_refuse_bad_shapes() {
        for frame in [Frame::open(7), Frame::data(7, b"hello"), Frame::close(7), Frame::window(7, 4096)] {
            assert_eq!(Frame::decode_room(&frame.encode_room(3, false)), Some((3, false, frame.clone())));
            assert_eq!(Frame::decode_room(&frame.encode_room(3, true)), Some((3, true, frame.clone())));
            assert_eq!(Frame::decode_agent(&frame.encode_agent(9)), Some((9, frame.clone())));
        }
        assert_eq!(Frame::window(1, 77).credit(), Some(77));
        assert_eq!(Frame::open(1).credit(), None);
        // Open and Close carry nothing, Data something (but not too much), Window four bytes.
        assert_eq!(Frame::decode_room(&[1, 0, 0, 0, 1, 1, 9]), None);
        assert_eq!(Frame::decode_room(&[1, 0, 0, 0, 1, 2]), None);
        assert_eq!(Frame::decode_room(&[1, 0, 0, 0, 1, 4, 0, 0]), None);
        assert_eq!(Frame::decode_room(&[1, 0, 0, 0, 1, 9]), None);
        assert_eq!(Frame::decode_room(&[1, 0, 0]), None);
        let big = Frame { stream: 1, kind: FrameKind::Data, payload: vec![0; MAX_PAYLOAD + 1] };
        assert_eq!(Frame::decode_room(&big.encode_room(0, false)), None);
        assert!(Frame::decode_room(&Frame::data(1, &vec![0; MAX_PAYLOAD]).encode_room(0, true)).is_some());
    }

    #[test]
    fn test_sealed_frames_are_bound_to_the_pair_and_their_order() {
        let key = [7u8; KEY_LENGTH];
        let frame = Frame::data(4, b"GET / HTTP/1.1");
        let packet = seal_frame(&key, "ana", "bo", 5, 2, true, &frame).unwrap();
        assert_eq!(open_frame(&key, "ana", "bo", 5, &packet), Some((2, true, frame.clone())));
        assert_eq!(open_frame(&key, "ana", "bo", 6, &packet), None, "replayed or reordered");
        assert_eq!(open_frame(&key, "ana", "cy", 5, &packet), None, "meant for someone else");
        assert_eq!(open_frame(&key, "cy", "bo", 5, &packet), None, "from someone else");
        assert_eq!(open_frame(&[8u8; KEY_LENGTH], "ana", "bo", 5, &packet), None, "another room");
        let mut tampered = packet.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(open_frame(&key, "ana", "bo", 5, &tampered), None);
        assert_eq!(open_frame(&key, "ana", "bo", 5, &packet[..10]), None);
        // The largest frame still opens.
        let largest = Frame::data(1, &vec![1; MAX_PAYLOAD]);
        let packet = seal_frame(&key, "a", "b", 0, 0, false, &largest).unwrap();
        assert_eq!(open_frame(&key, "a", "b", 0, &packet), Some((0, false, largest)));
    }

    #[test]
    fn test_streams_are_opened_before_use_and_capped() {
        let mut set = StreamSet::default();
        assert!(!set.from_opener(&Frame::data(1, b"x")), "never opened");
        assert!(set.from_opener(&Frame::open(1)));
        assert!(!set.from_opener(&Frame::open(1)), "opened twice");
        assert!(set.from_opener(&Frame::data(1, b"x")) && set.from_answerer(&Frame::data(1, b"y")));
        assert!(set.from_answerer(&Frame::window(1, 5)));
        assert!(!set.from_answerer(&Frame::open(2)), "only the opener opens");
        assert!(set.from_answerer(&Frame::close(1)));
        assert!(!set.from_opener(&Frame::data(1, b"x")), "closed");
        assert!(!set.from_opener(&Frame::close(1)));
        for stream in 0..MAX_STREAMS as u32 {
            assert!(set.from_opener(&Frame::open(100 + stream)));
        }
        assert!(!set.from_opener(&Frame::open(9999)), "one too many");
        assert_eq!(set.len(), MAX_STREAMS);
        assert_eq!(set.drain().len(), MAX_STREAMS);
        assert!(set.is_empty());
    }

    #[test]
    fn test_ask_first_needs_the_sharers_click() {
        let mut board = ServiceBoard::default();
        assert_eq!(board.request(1, "bo", 0), Ask::Refused(ServiceEnd::Stopped));
        assert!(board.share(1, "  Comfy\n UI ", false));
        assert!(!board.share(1, "again", false));
        assert_eq!(board.status()[0].label, "Comfy UI");
        assert_eq!(board.request(1, "bo", 0), Ask::Waiting);
        assert_eq!(board.request(1, "bo", 0), Ask::Waiting);
        assert!(!board.allowed(1, "bo"));
        assert_eq!(board.waiting(), vec![(1, "bo".to_string())]);
        assert_eq!(board.allow(1, "cy", 0), Err(ServiceEnd::Denied), "never asked");
        assert_eq!(board.allow(1, "bo", 0), Ok(()));
        assert!(board.allowed(1, "bo"));
        assert_eq!(board.request(1, "bo", 0), Ask::Granted);
        assert!(board.waiting().is_empty());
        assert!(board.remove(1, "bo"));
        assert!(!board.allowed(1, "bo"));
        assert!(!board.remove(1, "bo"));
    }

    #[test]
    fn test_open_services_let_anyone_in_up_to_the_cap() {
        let mut board = ServiceBoard::default();
        board.share(1, "web", true);
        for i in 0..MAX_SERVICE_USERS {
            assert_eq!(board.request(1, &format!("m{i}"), 0), Ask::Granted);
        }
        assert_eq!(board.request(1, "late", 0), Ask::Refused(ServiceEnd::Full));
        assert_eq!(board.status()[0].users.len(), MAX_SERVICE_USERS);
        assert!(board.remove(1, "m0"));
        assert_eq!(board.request(1, "late", 0), Ask::Granted);
    }

    #[test]
    fn test_switching_modes_keeps_who_is_in() {
        let mut board = ServiceBoard::default();
        board.share(1, "web", true);
        assert_eq!(board.request(1, "bo", 0), Ask::Granted);
        assert!(board.set_open(1, false, 0).is_empty());
        assert!(board.allowed(1, "bo"), "already in: stays");
        assert_eq!(board.request(1, "cy", 0), Ask::Waiting, "everyone else asks");
        assert_eq!(board.request(1, "di", 0), Ask::Waiting);
        // Opening again lets in those who were waiting.
        assert_eq!(board.set_open(1, true, 0), vec!["cy".to_string(), "di".to_string()]);
        assert!(board.allowed(1, "cy") && board.allowed(1, "di"));
        assert!(board.status()[0].open);
    }

    #[test]
    fn test_blocked_members_get_nothing_until_unblocked() {
        let mut board = ServiceBoard::default();
        board.share(1, "a", true);
        board.share(2, "b", false);
        board.request(1, "bo", 0);
        board.request(2, "bo", 0);
        assert_eq!(board.block("bo"), vec![1, 2]);
        assert!(!board.allowed(1, "bo") && board.waiting().is_empty());
        assert_eq!(board.request(1, "bo", 0), Ask::Refused(ServiceEnd::Blocked));
        assert_eq!(board.request(1, "cy", 0), Ask::Granted, "the others are not affected");
        assert_eq!(board.blocked(), vec!["bo".to_string()]);
        board.unblock("bo");
        assert_eq!(board.request(1, "bo", 0), Ask::Granted);
    }

    #[test]
    fn test_idle_members_give_their_place_back() {
        let mut board = ServiceBoard::default();
        board.share(1, "web", true);
        board.request(1, "bo", 0);
        board.request(1, "cy", 0);
        board.touch(1, "cy", SERVICE_IDLE_MS - 1);
        assert!(board.expire_idle(SERVICE_IDLE_MS - 1).is_empty());
        assert_eq!(board.expire_idle(SERVICE_IDLE_MS), vec![(1, "bo".to_string())]);
        assert!(board.allowed(1, "cy") && !board.allowed(1, "bo"));
    }

    #[test]
    fn test_stopping_and_losing_members() {
        let mut board = ServiceBoard::default();
        for id in 0..MAX_SERVICES as u8 {
            assert!(board.share(id, "s", false));
        }
        assert!(!board.share(9, "one too many", false));
        board.set_open(0, true, 0);
        board.request(0, "bo", 0);
        board.request(1, "bo", 0);
        board.request(1, "cy", 0);
        assert_eq!(board.remove_member("bo"), vec![0, 1]);
        assert_eq!(board.stop(1), vec!["cy".to_string()]);
        assert!(!board.is_shared(1));
        board.request(0, "di", 0);
        assert_eq!(board.stop_all(), vec![(0, "di".to_string())]);
        assert!(board.is_empty());
    }

    #[test]
    fn test_status_is_checked_by_everyone() {
        let info = |id: u8, label: &str| ServiceInfo { id, label: label.into(), open: false, users: vec![] };
        assert!(valid_services(&[info(0, "ComfyUI"), info(1, "wiki")]));
        assert!(!valid_services(&[info(0, "a"), info(0, "b")]), "same id twice");
        assert!(!valid_services(&[info(0, "two\nlines")]));
        assert!(!valid_services(&[info(200, "s")]), "ids keep the direction bit free");
        assert!(!valid_services(&[info(0, &"x".repeat(MAX_LABEL_CHARS + 1))]));
        assert!(!valid_services(&(0..=MAX_SERVICES as u8).map(|i| info(i, "s")).collect::<Vec<_>>()));
        let crowded = ServiceInfo { users: vec!["m".into(); MAX_SERVICE_USERS + 1], ..info(0, "s") };
        assert!(!valid_services(&[crowded]));
    }

    #[test]
    fn test_flow_control_never_lets_more_than_a_window_fly() {
        let mut credit = SendCredit::default();
        let mut window = ReceiveWindow::default();
        let mut sent = 0;
        loop {
            let n = credit.take(1 << 20);
            if n == 0 {
                break;
            }
            assert!(n <= MAX_PAYLOAD);
            assert!(window.received(n));
            sent += n;
        }
        assert_eq!(sent, STREAM_WINDOW as usize);
        assert!(!window.received(1), "past the window");
        // Small deliveries are confirmed together.
        assert_eq!(window.delivered(100), None);
        let confirmed = window.delivered(STREAM_WINDOW as usize / 4).unwrap();
        assert_eq!(confirmed, STREAM_WINDOW / 4 + 100);
        assert!(credit.add(confirmed));
        assert_eq!(credit.available(), confirmed);
        assert!(!credit.add(STREAM_WINDOW), "more credit than was ever used");
    }

    #[test]
    fn test_chans_map_both_ways() {
        let mut chans = Chans::default();
        let (a, new) = chans.open("bo", 1);
        assert!(new);
        assert_eq!(chans.open("bo", 1), (a, false));
        let (b, _) = chans.open("bo", 2);
        assert_ne!(a, b);
        assert_eq!(chans.peer(a), Some(("bo", 1)));
        assert_eq!(chans.chan("bo", 2), Some(b));
        let mut of_bo = chans.chans_of("bo");
        of_bo.sort();
        assert_eq!(of_bo, vec![(1, a), (2, b)]);
        assert_eq!(chans.close("bo", 1), Some(a));
        assert_eq!(chans.peer(a), None);
        assert_eq!(chans.clear(), vec![b]);
    }
}
