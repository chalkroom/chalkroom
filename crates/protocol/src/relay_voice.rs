//! Voice through a mutual member: two members in voice who can't link directly (the NAT
//! limit) still hear each other. Each encodes its microphone (Opus), seals every frame to
//! the other's session key and hands it to a member both are linked with, which passes the
//! packet on over its own link. The forwarder holds the room key, not that pair's key: it
//! can drop or delay packets, never hear, alter or forge them.
//!
//! Packet: `[flags][from 32][to 32][stream 8][seq u32][ciphertext + tag]`. The key is the
//! pair's ECDH secret bound to the sender, the nonce is `stream ‖ seq` (a stream id is
//! random per sender and session, so a nonce never repeats under a key), and everything
//! after the flags byte is authenticated. The plaintext starts with the sender's clock.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::ChaCha20Poly1305;
use sha2::{Digest, Sha256};

/// The data channel these packets travel on (unordered, never retransmitted).
pub const VOICE_LABEL: &str = "relay-voice";
/// Opus, mono, as every member encodes and decodes it.
pub const SAMPLE_RATE: u32 = 48_000;
pub const BITRATE: u32 = 32_000;
/// The largest encoded frame carried.
pub const MAX_FRAME_BYTES: usize = 1200;
pub const HEADER_LEN: usize = 1 + 32 + 32 + 8 + 4;
const CLOCK_LEN: usize = 8;
const TAG_LEN: usize = 16;
pub const MAX_PACKET_BYTES: usize = HEADER_LEN + CLOCK_LEN + MAX_FRAME_BYTES + TAG_LEN;
/// Set by the forwarder: a packet that was passed on once is never passed on again.
pub const FLAG_FORWARDED: u8 = 1;
/// A frame whose sender's clock is further than this from ours is not played: a forwarder
/// can't keep speech back and play it into the room later.
pub const MAX_SKEW_MS: u64 = 2 * 60 * 1000;
/// What a forwarder passes on per sender: packets a second, and in one burst.
pub const FORWARD_RATE: f64 = 120.0;
pub const FORWARD_BURST: f64 = 60.0;
/// How far behind the newest packet of a stream an unseen one is still taken.
const REPLAY_WINDOW: u32 = 64;
/// Streams remembered per sender (a new one starts with each of its sessions).
const MAX_STREAMS: usize = 8;

/// The key `sender` seals its voice with for the member it shares `shared` (ECDH) with.
pub fn voice_key(shared: &[u8; 32], sender: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"dchat:relay-voice:v1");
    hasher.update(shared);
    hasher.update((sender.len() as u64).to_be_bytes());
    hasher.update(sender.as_bytes());
    hasher.finalize().into()
}

/// What a forwarder (and the receiver, before opening) reads of a packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceHeader {
    pub forwarded: bool,
    pub from: String,
    pub to: String,
    pub stream: [u8; 8],
    pub seq: u32,
}

fn pubkey_bytes(pubkey: &str) -> Option<[u8; 32]> {
    hex::decode(pubkey).ok()?.try_into().ok()
}

fn nonce(packet: &[u8]) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&packet[65..77]);
    nonce
}

/// One encoded frame from `from` to `to`, sent at `sent_ms` on the sender's clock.
pub fn seal_voice(key: &[u8; 32], from: &str, to: &str, stream: [u8; 8], seq: u32, sent_ms: u64, frame: &[u8]) -> Option<Vec<u8>> {
    if frame.is_empty() || frame.len() > MAX_FRAME_BYTES {
        return None;
    }
    let mut packet = Vec::with_capacity(HEADER_LEN + CLOCK_LEN + frame.len() + TAG_LEN);
    packet.push(0);
    packet.extend_from_slice(&pubkey_bytes(from)?);
    packet.extend_from_slice(&pubkey_bytes(to)?);
    packet.extend_from_slice(&stream);
    packet.extend_from_slice(&seq.to_be_bytes());
    let mut plaintext = Vec::with_capacity(CLOCK_LEN + frame.len());
    plaintext.extend_from_slice(&sent_ms.to_be_bytes());
    plaintext.extend_from_slice(frame);
    let nonce = nonce(&packet);
    let ciphertext =
        ChaCha20Poly1305::new(key.into()).encrypt((&nonce).into(), Payload { msg: &plaintext, aad: &packet[1..HEADER_LEN] }).ok()?;
    packet.extend_from_slice(&ciphertext);
    Some(packet)
}

/// The header of a packet of plausible size.
pub fn read_header(packet: &[u8]) -> Option<VoiceHeader> {
    if packet.len() <= HEADER_LEN + CLOCK_LEN + TAG_LEN || packet.len() > MAX_PACKET_BYTES || packet[0] & !FLAG_FORWARDED != 0 {
        return None;
    }
    Some(VoiceHeader {
        forwarded: packet[0] & FLAG_FORWARDED != 0,
        from: hex::encode(&packet[1..33]),
        to: hex::encode(&packet[33..65]),
        stream: packet[65..73].try_into().ok()?,
        seq: u32::from_be_bytes(packet[73..77].try_into().ok()?),
    })
}

/// The forwarder's mark, on the copy it passes on.
pub fn mark_forwarded(packet: &mut [u8]) {
    if let Some(flags) = packet.first_mut() {
        *flags |= FLAG_FORWARDED;
    }
}

/// Open a packet with the key of the sender its header names: `(sent_ms, frame)`.
pub fn open_voice(key: &[u8; 32], packet: &[u8]) -> Option<(u64, Vec<u8>)> {
    read_header(packet)?;
    let nonce = nonce(packet);
    let plaintext = ChaCha20Poly1305::new(key.into())
        .decrypt((&nonce).into(), Payload { msg: &packet[HEADER_LEN..], aad: &packet[1..HEADER_LEN] })
        .ok()?;
    let sent_ms = u64::from_be_bytes(plaintext.get(..CLOCK_LEN)?.try_into().ok()?);
    Some((sent_ms, plaintext[CLOCK_LEN..].to_vec()))
}

/// Whether a frame sent at `sent_ms` (the sender's clock) may still be played at `now_ms`.
pub fn is_fresh(sent_ms: u64, now_ms: u64) -> bool {
    sent_ms.abs_diff(now_ms) <= MAX_SKEW_MS
}

/// Receiver side, per sender: every packet is played at most once, whatever a forwarder
/// sends again.
#[derive(Debug, Default)]
pub struct Replay {
    /// Per stream: the highest sequence number taken, and which of the 64 before it were.
    streams: Vec<([u8; 8], u32, u64)>,
}

impl Replay {
    /// Whether packet `seq` of `stream` is new (and note it).
    pub fn accept(&mut self, stream: [u8; 8], seq: u32) -> bool {
        let Some(entry) = self.streams.iter_mut().find(|(id, _, _)| *id == stream) else {
            if self.streams.len() == MAX_STREAMS {
                self.streams.remove(0);
            }
            self.streams.push((stream, seq, 0));
            return true;
        };
        let (_, highest, seen) = entry;
        if seq > *highest {
            let step = seq - *highest;
            *seen = if step >= 64 { 0 } else { (*seen << step) | (1 << (step - 1)) };
            *highest = seq;
            return true;
        }
        let behind = *highest - seq;
        if behind == 0 || behind > REPLAY_WINDOW {
            return false;
        }
        let bit = 1u64 << (behind - 1);
        if *seen & bit != 0 {
            return false;
        }
        *seen |= bit;
        true
    }
}

/// Forwarder side, per sender: a token bucket, so nobody turns a member into a relay for
/// more than a voice stream.
#[derive(Debug)]
pub struct ForwardBudget {
    tokens: f64,
    at_ms: f64,
}

impl ForwardBudget {
    pub fn new(now_ms: f64) -> Self {
        Self { tokens: FORWARD_BURST, at_ms: now_ms }
    }

    pub fn allow(&mut self, now_ms: f64) -> bool {
        let elapsed = (now_ms - self.at_ms).max(0.0);
        self.at_ms = now_ms;
        self.tokens = (self.tokens + elapsed / 1000.0 * FORWARD_RATE).min(FORWARD_BURST);
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nostr::NostrBurnerKey;

    fn pair() -> (NostrBurnerKey, NostrBurnerKey, NostrBurnerKey) {
        (NostrBurnerKey::generate().unwrap(), NostrBurnerKey::generate().unwrap(), NostrBurnerKey::generate().unwrap())
    }

    #[test]
    fn a_frame_opens_only_for_the_member_it_is_sealed_to() {
        let (ana, bo, cy) = pair();
        let (a, c) = (ana.pubkey().to_string(), cy.pubkey().to_string());
        let sending = voice_key(&ana.shared_key(&c).unwrap(), &a);
        let mut packet = seal_voice(&sending, &a, &c, [7; 8], 42, 1_000, b"opus frame").unwrap();
        let header = read_header(&packet).unwrap();
        assert_eq!((header.from.as_str(), header.to.as_str(), header.seq, header.forwarded), (a.as_str(), c.as_str(), 42, false));
        // The forwarder marks its copy; the seal still holds.
        mark_forwarded(&mut packet);
        assert!(read_header(&packet).unwrap().forwarded);
        let receiving = voice_key(&cy.shared_key(&a).unwrap(), &a);
        assert_eq!(open_voice(&receiving, &packet), Some((1_000, b"opus frame".to_vec())));
        // Not with the forwarder's key, nor with the key of the other direction.
        assert_eq!(open_voice(&voice_key(&bo.shared_key(&a).unwrap(), &a), &packet), None);
        assert_eq!(open_voice(&voice_key(&cy.shared_key(&a).unwrap(), &c), &packet), None);
        // Nothing in it can be changed: recipient, sequence number, content.
        for at in [1, 40, 70, 76, HEADER_LEN + 2, packet.len() - 1] {
            let mut forged = packet.clone();
            forged[at] ^= 1;
            assert_eq!(open_voice(&receiving, &forged), None, "byte {at}");
        }
        // The same frame under another sequence number is another ciphertext.
        let again = seal_voice(&sending, &a, &c, [7; 8], 43, 1_000, b"opus frame").unwrap();
        assert_ne!(packet[HEADER_LEN..], again[HEADER_LEN..]);
    }

    #[test]
    fn sizes_are_bounded() {
        let key = [1; 32];
        let (a, c) = ("11".repeat(32), "22".repeat(32));
        assert!(seal_voice(&key, &a, &c, [0; 8], 0, 0, &[]).is_none());
        assert!(seal_voice(&key, &a, &c, [0; 8], 0, 0, &vec![0; MAX_FRAME_BYTES + 1]).is_none());
        assert!(seal_voice(&key, "short", &c, [0; 8], 0, 0, b"x").is_none());
        let largest = seal_voice(&key, &a, &c, [0; 8], 0, 0, &vec![0; MAX_FRAME_BYTES]).unwrap();
        assert_eq!(largest.len(), MAX_PACKET_BYTES);
        assert!(read_header(&largest).is_some());
        assert!(read_header(&[largest.clone(), vec![0]].concat()).is_none());
        assert!(read_header(&largest[..HEADER_LEN + 10]).is_none());
        let mut flags = largest;
        flags[0] = 2;
        assert!(read_header(&flags).is_none());
    }

    #[test]
    fn every_packet_is_taken_once() {
        let mut replay = Replay::default();
        assert!(replay.accept([1; 8], 10));
        assert!(!replay.accept([1; 8], 10));
        assert!(replay.accept([1; 8], 12));
        assert!(replay.accept([1; 8], 11));
        assert!(!replay.accept([1; 8], 11) && !replay.accept([1; 8], 12));
        assert!(replay.accept([1; 8], 500));
        // Too far behind to know: refused.
        assert!(!replay.accept([1; 8], 400));
        assert!(replay.accept([1; 8], 499) && !replay.accept([1; 8], 499));
        // Another stream of the same sender (it rejoined) counts by itself.
        assert!(replay.accept([2; 8], 0));
        assert!(!replay.accept([2; 8], 0));
        assert!(!replay.accept([1; 8], 500));
    }

    #[test]
    fn old_frames_are_not_played() {
        assert!(is_fresh(1_000_000, 1_000_000 + MAX_SKEW_MS));
        assert!(is_fresh(1_000_000 + MAX_SKEW_MS, 1_000_000));
        assert!(!is_fresh(1_000_000, 1_000_001 + MAX_SKEW_MS));
    }

    #[test]
    fn a_forwarder_passes_on_a_voice_stream_and_no_flood() {
        let mut budget = ForwardBudget::new(0.0);
        let burst = (0..200).filter(|_| budget.allow(0.0)).count();
        assert_eq!(burst, FORWARD_BURST as usize);
        // A frame every 20 ms goes through for as long as it likes.
        let mut now = 1000.0;
        for _ in 0..500 {
            now += 20.0;
            assert!(budget.allow(now));
        }
    }
}
