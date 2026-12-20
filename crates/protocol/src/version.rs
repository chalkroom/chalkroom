//! Protocol version: members link only with members on the same version, so the
//! messages they exchange never need to stay compatible with older or newer clients.

use crate::messages::RelayFrame;
use serde::{Deserialize, Serialize};

/// Bump whenever members on the old and new code could misunderstand each other: the
/// encoding of any signal or room message (the `wire_format_matches_protocol_version`
/// test catches those), signed bytes, the file chunk layout, or a rule every member must
/// apply alike (caps, gossip, the chat log's rules and sync, rekey, admin succession, the
/// away grace).
///
/// Never change how a plain room's relay topic is derived (`hash_room_topic`): members on
/// different versions only notice each other (and show the reload banner) on a shared topic.
pub const PROTOCOL_VERSION: u32 = 19;

/// Every signal's plaintext is padded to one of a few sizes before the room-key encryption,
/// so relays can't tell a presence beacon from a handshake by its length: everything that
/// fits takes `RELAY_PAD_BASE` bytes (ICE batches are split to fit), larger signals (a
/// forwarded rekey with many grants) the next power of two up to `RELAY_PAD_MAX_POW2`, then
/// `RELAY_PAD_LAST` (public relays drop events over 64 KiB). Padding is trailing JSON
/// whitespace, so every version still reads `v` first.
pub const RELAY_PAD_BASE: usize = 2048;
pub const RELAY_PAD_MAX_POW2: usize = 32 * 1024;
pub const RELAY_PAD_LAST: usize = 48 * 1024;

/// The padded length of a signal whose JSON takes `len` bytes.
pub fn relay_pad_len(len: usize) -> usize {
    if len <= RELAY_PAD_BASE {
        RELAY_PAD_BASE
    } else if len <= RELAY_PAD_MAX_POW2 {
        len.next_power_of_two()
    } else if len <= RELAY_PAD_LAST {
        RELAY_PAD_LAST
    } else {
        len
    }
}

/// The length of a padded signal's JSON without its padding.
pub fn unpadded_len(json: &[u8]) -> usize {
    json.trim_ascii_end().len()
}

/// What travels through the relays (encrypted with the room key): the sender's protocol
/// version and its signal. Every version must keep `v` readable, whatever `payload` becomes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VersionedSignal<T> {
    pub v: u32,
    pub payload: T,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedSignal {
    Signal(RelayFrame),
    /// From a member on another protocol version: its payload is not parsed.
    OtherVersion(u32),
    Invalid,
}

/// `signal` as the relays carry it (before the room-key encryption), padded (`relay_pad_len`).
pub fn encode_signal(signal: &RelayFrame, version: u32) -> serde_json::Result<Vec<u8>> {
    let mut json = serde_json::to_vec(&VersionedSignal { v: version, payload: signal })?;
    json.resize(relay_pad_len(json.len()), b' ');
    Ok(json)
}

/// Read the version first, and parse the payload only when it matches `version`.
pub fn decode_signal(json: &[u8], version: u32) -> DecodedSignal {
    #[derive(Deserialize)]
    struct VersionOnly {
        v: u32,
    }
    match serde_json::from_slice::<VersionOnly>(json) {
        Ok(VersionOnly { v }) if v != version => DecodedSignal::OtherVersion(v),
        Ok(_) => match serde_json::from_slice::<VersionedSignal<RelayFrame>>(json) {
            Ok(signal) => DecodedSignal::Signal(signal.payload),
            Err(_) => DecodedSignal::Invalid,
        },
        Err(_) => DecodedSignal::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{encrypt_chunk, EncryptedPayload, CHUNK_SIZE};
    use crate::transfer;
    use crate::messages::*;
    use crate::nostr::hash_room_topic;
    use crate::input::{encode_events, seal_input, InputEvent, InputLane};
    use crate::keycodes::DomCode;
    use crate::password::{password_room_key, password_room_topic, stretch_password};
    use crate::chat_log;
    use crate::admission;
    use crate::tunnel::{self, Frame, ServiceEnd, ServiceInfo};
    use crate::folder::{self, FolderEntry, FolderInfo};
    use crate::media::{self, MediaInfo, MediaKind, Thumbnail, WAVEFORM_BARS};
    use crate::succession;
    use crate::presence;
    use crate::relay_role;
    use sha2::{Digest, Sha256};

    /// The wire fingerprint recorded for the current version. When the test below fails,
    /// bump `PROTOCOL_VERSION` and record the new pair here.
    const RECORDED: (u32, &str) = (19, "cd61ca5a6f909a8febe97b1f2819691f6fe8614357f2638a1aaa770d207fb024");

    fn sealed() -> EncryptedPayload {
        EncryptedPayload { nonce: "n".into(), ciphertext: "c".into() }
    }

    /// One sample of every relay signal. Adding a variant breaks the exhaustive match
    /// below; add its sample here too.
    fn relay_signals() -> Vec<RelaySignal> {
        vec![
            RelaySignal::Presence,
            RelaySignal::PeerLeft,
            RelaySignal::Sealed { to: "b".into(), sealed: sealed() },
            RelaySignal::JoinRequest { name: "Ana".into() },
        ]
    }

    fn frame(signal: RelaySignal) -> RelayFrame {
        RelayFrame { from: "a".into(), cert: "c".into(), signal }
    }

    fn relay_signal_kind(signal: &RelaySignal) -> &'static str {
        match signal {
            RelaySignal::Presence => "Presence",
            RelaySignal::PeerLeft => "PeerLeft",
            RelaySignal::Sealed { .. } => "Sealed",
            RelaySignal::JoinRequest { .. } => "JoinRequest",
        }
    }

    /// One sample of every signal (sealed inside `RelaySignal::Sealed`, or sent over a
    /// link). Adding a variant breaks the exhaustive match below; add its sample here too.
    fn signals() -> Vec<SignalPayload> {
        vec![
            SignalPayload::Presence,
            SignalPayload::Offer { to: "b".into(), sdp: "v=0".into() },
            SignalPayload::Answer { to: "b".into(), sdp: "v=0".into() },
            SignalPayload::IceBatch {
                to: "b".into(),
                candidates: vec![IceCandidateData {
                    candidate: "candidate:1".into(),
                    sdp_mid: Some("0".into()),
                    sdp_m_line_index: Some(0),
                }],
            },
            SignalPayload::PeerLeft,
            SignalPayload::RekeyForward {
                to: "b".into(),
                envelope: Box::new(RoomEnvelope {
                    id: "id".into(),
                    author: "a".into(),
                    ts: 1,
                    body: RoomBody::AdminRekey { kicked: None, grants: vec![SealedGrant { to: "b".into(), payload: sealed() }] },
                    sig: "sig".into(),
                }),
            },
            SignalPayload::JoinRequest { name: "Ana".into() },
            SignalPayload::JoinAnswer {
                to: "b".into(),
                decision: admission::JoinDecision { secret: Some("s".into()), proof: "p".into() },
            },
        ]
    }

    fn signal_kind(signal: &SignalPayload) -> &'static str {
        match signal {
            SignalPayload::Presence => "Presence",
            SignalPayload::Offer { .. } => "Offer",
            SignalPayload::Answer { .. } => "Answer",
            SignalPayload::IceBatch { .. } => "IceBatch",
            SignalPayload::PeerLeft => "PeerLeft",
            SignalPayload::RekeyForward { .. } => "RekeyForward",
            SignalPayload::JoinRequest { .. } => "JoinRequest",
            SignalPayload::JoinAnswer { .. } => "JoinAnswer",
        }
    }

    /// One sample of every room message. Adding a variant breaks the exhaustive match
    /// below; add its sample here too.
    fn bodies() -> Vec<RoomBody> {
        let envelope = RoomEnvelope {
            id: "id".into(),
            author: "a".into(),
            ts: 1,
            body: RoomBody::Chat { text: "hi".into(), reply_to: None },
            sig: "sig".into(),
        };
        let window = SyncWindow { start: 0, count: 1, hash: 2 };
        vec![
            RoomBody::Hello { name: "Ana".into(), join_ts: 1, admin_proof: Some("p".into()) },
            RoomBody::LinkState { seq: 1, direct: vec!["b".into()] },
            RoomBody::Chat { text: "hi".into(), reply_to: Some("m".into()) },
            RoomBody::Pin { target: "m".into(), on: true },
            RoomBody::Poll { question: "Where?".into(), options: vec!["Park".into(), "Beach".into()] },
            RoomBody::Vote { target: "p".into(), option: Some(1) },
            RoomBody::FolderRefreshAsk { to: "b".into(), folder_id: "f".into() },
            RoomBody::VoiceState {
                seq: 1,
                in_voice: true,
                voice_ts: 2,
                mic_muted: false,
                video: VideoKind::Camera,
                video_ts: 3,
                relay: true,
                hand: true,
            },
            RoomBody::FileOffer {
                file_id: "f".into(),
                name: "a.webm".into(),
                size: 4,
                mime_type: "audio/webm;codecs=opus".into(),
                caption: Some("c".into()),
                media: Some(MediaInfo {
                    kind: MediaKind::Voice,
                    width: 1,
                    height: 2,
                    duration_ms: 3,
                    thumb: Some(Thumbnail { mime_type: "image/webp".into(), data: "AAAA".into() }),
                    waveform: Some(vec![5; WAVEFORM_BARS]),
                }),
                folder: Some(FolderInfo { files: 9, live: true }),
                hash: Some("ab".repeat(32)),
            },
            RoomBody::FolderList { to: "b".into(), folder_id: "f".into(), path: "a/b".into(), from: 200 },
            RoomBody::FolderPage {
                to: "b".into(),
                folder_id: "f".into(),
                path: "a/b".into(),
                from: 200,
                entries: Some(vec![
                    FolderEntry { name: "d".into(), size: 0, modified: 0, file_id: None },
                    FolderEntry { name: "a.txt".into(), size: 4, modified: 5, file_id: Some("g".into()) },
                ]),
                next: Some(202),
            },
            RoomBody::FileRequest { to: "b".into(), file_id: "f".into(), from_chunk: 7, until_chunk: Some(71) },
            RoomBody::FileCancel { to: Some("b".into()), file_id: "f".into() },
            RoomBody::FileQueued { to: "b".into(), file_id: "f".into(), position: 1 },
            RoomBody::FileLinkSignal {
                to: "b".into(),
                link: 1,
                from_dialer: true,
                signal: SignalPayload::Offer { to: "b".into(), sdp: "v=0".into() },
            },
            RoomBody::SyncSummary { to: "b".into(), horizon: Some(1), windows: vec![window] },
            RoomBody::SyncAsk { to: "b".into(), horizon: None, level: 1, starts: vec![0] },
            RoomBody::SyncDiff { to: "b".into(), ids: vec!["id".into()], level: 2, windows: vec![window], last: true },
            RoomBody::SyncWant { to: "b".into(), ids: vec!["id".into()] },
            RoomBody::SyncBatch { to: "b".into(), envelopes: vec![envelope], last: false },
            RoomBody::Typing,
            RoomBody::Reaction { target: "m".into(), emoji: "👍".into(), on: true },
            RoomBody::Edit { target: "m".into(), text: "hello".into() },
            RoomBody::Delete { target: "m".into() },
            RoomBody::Dm { sealed: sealed() },
            RoomBody::LinkSignal { to: "b".into(), signal: SignalPayload::Offer { to: "b".into(), sdp: "v=0".into() } },
            RoomBody::RoutedSignal { to: "b".into(), sealed: sealed() },
            RoomBody::Knock { who: "b".into() },
            RoomBody::NewerVersion { v: 11 },
            RoomBody::AdminRekey {
                kicked: Some("c".into()),
                grants: vec![SealedGrant { to: "b".into(), payload: sealed() }],
            },
            RoomBody::AdminHandover { promote: true, sealed: sealed() },
            RoomBody::AdminWipe,
            RoomBody::ControlStatus { seq: 1, available: true, controllers: 2, mouse_keyboard: Some("b".into()), pads: vec![None, Some("c".into())] },
            RoomBody::ControlRequest { to: "s".into(), mouse_keyboard: true, controller: true },
            RoomBody::ControlGrant { to: "b".into(), mouse_keyboard: false, pad: Some(1), reason: Some(ControlEnd::TakenOver) },
            RoomBody::ControlRelease { to: "s".into() },
            RoomBody::LinkCheck { to: "b".into(), reply: true },
            RoomBody::ServiceStatus {
                seq: 1,
                services: vec![ServiceInfo { id: 2, label: "ComfyUI".into(), open: true, users: vec!["b".into()] }],
            },
            RoomBody::ServiceRequest { to: "s".into(), service: 2 },
            RoomBody::ServiceGrant { to: "b".into(), service: 2, allowed: false, reason: Some(ServiceEnd::Full) },
            RoomBody::ServiceRelease { to: "s".into(), service: 2 },
            RoomBody::Leave,
        ]
    }

    fn body_kind(body: &RoomBody) -> &'static str {
        match body {
            RoomBody::Hello { .. } => "Hello",
            RoomBody::Mirrors { .. } => "Mirrors",
            RoomBody::LinkState { .. } => "LinkState",
            RoomBody::Chat { .. } => "Chat",
            RoomBody::VoiceState { .. } => "VoiceState",
            RoomBody::FileOffer { .. } => "FileOffer",
            RoomBody::FolderList { .. } => "FolderList",
            RoomBody::FolderPage { .. } => "FolderPage",
            RoomBody::FileRequest { .. } => "FileRequest",
            RoomBody::FileCancel { .. } => "FileCancel",
            RoomBody::FileQueued { .. } => "FileQueued",
            RoomBody::FileLinkSignal { .. } => "FileLinkSignal",
            RoomBody::SyncSummary { .. } => "SyncSummary",
            RoomBody::SyncAsk { .. } => "SyncAsk",
            RoomBody::SyncDiff { .. } => "SyncDiff",
            RoomBody::SyncWant { .. } => "SyncWant",
            RoomBody::SyncBatch { .. } => "SyncBatch",
            RoomBody::Typing => "Typing",
            RoomBody::Reaction { .. } => "Reaction",
            RoomBody::Edit { .. } => "Edit",
            RoomBody::Delete { .. } => "Delete",
            RoomBody::Pin { .. } => "Pin",
            RoomBody::Poll { .. } => "Poll",
            RoomBody::Vote { .. } => "Vote",
            RoomBody::FolderRefreshAsk { .. } => "FolderRefreshAsk",
            RoomBody::Dm { .. } => "Dm",
            RoomBody::LinkSignal { .. } => "LinkSignal",
            RoomBody::RoutedSignal { .. } => "RoutedSignal",
            RoomBody::Knock { .. } => "Knock",
            RoomBody::NewerVersion { .. } => "NewerVersion",
            RoomBody::AdminRekey { .. } => "AdminRekey",
            RoomBody::AdminHandover { .. } => "AdminHandover",
            RoomBody::AdminWipe => "AdminWipe",
            RoomBody::ControlStatus { .. } => "ControlStatus",
            RoomBody::ControlRequest { .. } => "ControlRequest",
            RoomBody::ControlGrant { .. } => "ControlGrant",
            RoomBody::ControlRelease { .. } => "ControlRelease",
            RoomBody::LinkCheck { .. } => "LinkCheck",
            RoomBody::ServiceStatus { .. } => "ServiceStatus",
            RoomBody::ServiceRequest { .. } => "ServiceRequest",
            RoomBody::ServiceGrant { .. } => "ServiceGrant",
            RoomBody::ServiceRelease { .. } => "ServiceRelease",
            RoomBody::Leave => "Leave",
        }
    }

    /// A hash over the encoding of everything members exchange.
    fn wire_fingerprint() -> String {
        let mut wire: Vec<String> = Vec::new();
        for signal in relay_signals() {
            wire.push(String::from_utf8(encode_signal(&frame(signal), 0).unwrap()).unwrap());
        }
        wire.push(format!("{RELAY_PAD_BASE} {RELAY_PAD_MAX_POW2} {RELAY_PAD_LAST}"));
        wire.push(String::from_utf8(relay_key_message("t", "k")).unwrap());
        for signal in signals() {
            wire.push(serde_json::to_string(&signal).unwrap());
        }
        for body in bodies() {
            wire.push(String::from_utf8(RoomEnvelope::signed_bytes("adm", "id", "a", 1, &body).unwrap()).unwrap());
        }
        for video in [VideoKind::None, VideoKind::Camera, VideoKind::Screen] {
            wire.push(serde_json::to_string(&video).unwrap());
        }
        wire.push(serde_json::to_string(&DmContent { text: "psst".into() }).unwrap());
        wire.push(serde_json::to_string(&RoomGrant { room: "r".into(), key: "k".into() }).unwrap());
        wire.push(String::from_utf8(admin_proof_message("r", "s")).unwrap());
        wire.push(serde_json::to_string(&HandoverContent { admsk: "k".into(), ranking: vec!["b".into()] }).unwrap());
        wire.push(format!("{} {}", succession::ADMIN_ABSENT_MS, MAX_RANKING));
        // Away and return: how long a member out of reach keeps its place.
        wire.push(presence::AWAY_GRACE_MS.to_string());
        // A room-wide wipe: how long it is obeyed.
        wire.push(format!("{WIPE_MAX_AGE_MS} {WIPE_MAX_AHEAD_MS}"));
        // Who stays on the relays, and how long members join them for a knock.
        wire.push(format!(
            "{} {} {} {}",
            relay_role::INTRODUCERS,
            relay_role::LEAVE_HOLD_MS,
            relay_role::KNOCK_WINDOW_MS,
            relay_role::KNOCK_AGAIN_MS
        ));
        wire.push(hash_room_topic("r"));
        // Waiting rooms: the room key and topic behind the door, and the door's pace.
        let admitted = admission::admitted_room_key(&[1; 32], &admission::admission_secret(&crate::nostr::NostrBurnerKey::from_secret_hex(&"01".repeat(32)).unwrap()));
        wire.push(format!(
            "{} {} {} {} {} {} {}",
            hex::encode(admitted),
            admission::admitted_room_topic("r", &admitted),
            admission::REQUEST_EVERY_MS,
            admission::REQUEST_EXPIRES_MS,
            admission::MAX_WAITING,
            admission::ANSWER_AGAIN_MS,
            admission::MAX_REQUEST_NAME_BYTES
        ));
        // Remote-control input: every event's binary encoding, the packet header, the keys.
        wire.push(hex::encode(encode_events(&crate::input::tests::samples()).unwrap()));
        let packet = seal_input(&[7; 32], "a", "b", InputLane::Events, 9, &[InputEvent::Alive]).unwrap();
        wire.push(format!("{:?} {}", &packet[..5], packet.len()));
        wire.push(DomCode::ALL.iter().map(|k| format!("{}={}", k.as_code(), k.hid())).collect::<Vec<_>>().join(","));
        wire.push(password_room_topic("r", &password_room_key(&[1; 32], &stretch_password("pw", &[2; 16]).unwrap())));
        // File chunks: the header layout (the rest is a random nonce and ciphertext).
        let packet = encrypt_chunk(&[7; 32], &[1; 16], 2, 3, b"data").unwrap();
        wire.push(format!("{:?} {} {}", &packet[..24], packet.len(), CHUNK_SIZE));
        // Parallel transfers: limits and acknowledgement pace every member applies alike.
        wire.push(format!(
            "{} {} {} {} {} {} {} {}",
            transfer::MAX_FILE_CONNECTIONS,
            transfer::SEND_WINDOW_CHUNKS,
            transfer::ACK_EVERY_CHUNKS,
            transfer::ACK_EVERY_MS,
            transfer::RANGE_CHUNKS,
            transfer::MAX_SOURCES,
            transfer::RANGE_STALL_MS,
            transfer::MAX_STRIKES
        ));
        // The chat log: what every member keeps and how members compare logs.
        wire.push(format!(
            "{} {} {} {} {:?} {} {} {}",
            chat_log::CHAT_LOG_BUDGET,
            chat_log::MAX_FUTURE_SKEW_MS,
            chat_log::MAX_ENTRY_BYTES,
            chat_log::MAX_ID_CHARS,
            chat_log::SYNC_SPANS,
            chat_log::SYNC_LIST_MAX,
            chat_log::SYNC_WANT_MAX,
            chat_log::entry_fingerprint("id")
        ));
        // Media previews: what every member accepts in a file card.
        for kind in [MediaKind::Image, MediaKind::Video, MediaKind::Audio, MediaKind::Voice] {
            wire.push(serde_json::to_string(&kind).unwrap());
        }
        wire.push(format!(
            "{} {:?} {} {} {}",
            media::THUMB_MAX_BYTES,
            media::THUMB_TYPES,
            media::WAVEFORM_BARS,
            media::MAX_MEDIA_DIMENSION,
            media::MAX_MEDIA_DURATION_MS
        ));
        for mime in ["image/png", "image/jpg", "image/svg+xml", "video/quicktime", "audio/x-m4a", "audio/webm;codecs=opus"] {
            wire.push(format!("{mime}={:?}", media::preview_type(mime)));
        }
        // File mirrors: what a list may hold, and the hash cards carry.
        let mut hasher = crate::mirror::ContentHasher::default();
        hasher.update(b"abc");
        wire.push(format!(
            "{} {} {} {}",
            crate::mirror::MAX_MIRRORED,
            crate::mirror::MAX_FILE_ID_CHARS,
            crate::mirror::HASH_HEX_CHARS,
            hasher.finish()
        ));
        // Verify a member: the code two members compare. Disappearing messages: the limits.
        wire.push(format!(
            "{:?} {} {} {} {} {}",
            crate::verify::safety_code("adm", "a", "b"),
            crate::room::MIN_TTL_SECS,
            crate::room::MAX_TTL_SECS,
            crate::room::MIN_EXP_SECS,
            crate::room::MAX_EXP_SECS,
            crate::room::LEAVE_REKEY_DELAY_MS
        ));
        // Voice through a mutual member: the packet, its key and its limits.
        {
            use crate::relay_voice as rv;
            let key = rv::voice_key(&[3; 32], &"11".repeat(32));
            let packet = rv::seal_voice(&key, &"11".repeat(32), &"22".repeat(32), [4; 8], 5, 6, b"frame").unwrap();
            wire.push(hex::encode(packet));
            wire.push(format!(
                "{} {} {} {} {} {} {} {}",
                rv::VOICE_LABEL,
                rv::SAMPLE_RATE,
                rv::BITRATE,
                rv::MAX_FRAME_BYTES,
                rv::HEADER_LEN,
                rv::MAX_SKEW_MS,
                rv::FORWARD_RATE,
                rv::FORWARD_BURST
            ));
        }
        // Shared folders: what a listing may hold and name.
        wire.push(format!(
            "{} {} {} {} {} {:?} {}",
            folder::FOLDER_PAGE,
            folder::FOLDER_PAGE_NAME_BYTES,
            folder::MAX_NAME_BYTES,
            folder::MAX_DEPTH,
            folder::MAX_PATH_BYTES,
            folder::path_segments("a/.b"),
            folder::is_hidden(".a")
        ));
        // Forwarded services: frames, the sealed packet's header, limits and reasons.
        for frame in [Frame::open(1), Frame::data(2, b"d"), Frame::close(3), Frame::window(4, 5)] {
            wire.push(hex::encode(frame.encode_room(6, false)));
            wire.push(hex::encode(frame.encode_room(6, true)));
        }
        let packet = tunnel::seal_frame(&[7; 32], "a", "b", 9, 1, false, &Frame::open(1)).unwrap();
        wire.push(format!("{:?} {} {}", &packet[..4], packet.len(), tunnel::TUNNEL_LABEL));
        wire.push(format!(
            "{} {} {} {} {} {} {}",
            tunnel::MAX_SERVICES,
            tunnel::MAX_SERVICE_USERS,
            tunnel::MAX_STREAMS,
            tunnel::STREAM_WINDOW,
            tunnel::MAX_PAYLOAD,
            tunnel::SERVICE_IDLE_MS,
            tunnel::MAX_LABEL_CHARS
        ));
        for end in [ServiceEnd::Denied, ServiceEnd::Revoked, ServiceEnd::Full, ServiceEnd::Blocked, ServiceEnd::Stopped, ServiceEnd::Idle] {
            wire.push(serde_json::to_string(&end).unwrap());
        }
        // Polls: the limits every member checks alike.
        wire.push(format!(
            "{} {} {} {}",
            crate::poll::MIN_OPTIONS,
            crate::poll::MAX_OPTIONS,
            crate::poll::MAX_QUESTION_CHARS,
            crate::poll::MAX_OPTION_CHARS
        ));
        hex::encode(Sha256::digest(wire.join("\n").as_bytes()))
    }

    #[test]
    fn test_samples_cover_every_variant_once() {
        let kinds: std::collections::HashSet<_> = relay_signals().iter().map(relay_signal_kind).collect();
        assert_eq!(kinds.len(), relay_signals().len());
        let kinds: std::collections::HashSet<_> = signals().iter().map(signal_kind).collect();
        assert_eq!(kinds.len(), signals().len());
        let kinds: std::collections::HashSet<_> = bodies().iter().map(body_kind).collect();
        assert_eq!(kinds.len(), bodies().len());
    }

    #[test]
    fn wire_format_matches_protocol_version() {
        let current = wire_fingerprint();
        assert_eq!(
            RECORDED.0, PROTOCOL_VERSION,
            "PROTOCOL_VERSION changed: record its fingerprint, RECORDED = ({PROTOCOL_VERSION}, \"{current}\")"
        );
        assert_eq!(
            RECORDED.1, current,
            "The wire format changed: members on the previous build would misread it. Bump PROTOCOL_VERSION \
             and set RECORDED = (<new version>, \"{current}\")"
        );
    }

    #[test]
    fn test_same_version_signals_roundtrip() {
        for signal in relay_signals() {
            let json = encode_signal(&frame(signal.clone()), 4).unwrap();
            assert_eq!(decode_signal(&json, 4), DecodedSignal::Signal(frame(signal)));
        }
    }

    #[test]
    fn test_every_routine_signal_has_the_same_padded_size() {
        for signal in relay_signals() {
            let json = encode_signal(&frame(signal), PROTOCOL_VERSION).unwrap();
            assert_eq!(json.len(), RELAY_PAD_BASE);
            assert!(json[unpadded_len(&json)..].iter().all(|b| *b == b' '));
        }
        // A larger signal takes the next bucket, never a size of its own.
        let big = RelaySignal::Sealed { to: "b".into(), sealed: EncryptedPayload { nonce: "n".into(), ciphertext: "c".repeat(5000) } };
        assert_eq!(encode_signal(&frame(big), PROTOCOL_VERSION).unwrap().len(), 8192);
    }

    #[test]
    fn test_padding_buckets() {
        assert_eq!(relay_pad_len(0), RELAY_PAD_BASE);
        assert_eq!(relay_pad_len(RELAY_PAD_BASE), RELAY_PAD_BASE);
        assert_eq!(relay_pad_len(RELAY_PAD_BASE + 1), 2 * RELAY_PAD_BASE);
        assert_eq!(relay_pad_len(RELAY_PAD_MAX_POW2), RELAY_PAD_MAX_POW2);
        assert_eq!(relay_pad_len(RELAY_PAD_MAX_POW2 + 1), RELAY_PAD_LAST);
        assert_eq!(relay_pad_len(RELAY_PAD_LAST + 1), RELAY_PAD_LAST + 1);
        assert!(RELAY_PAD_BASE.is_power_of_two() && RELAY_PAD_MAX_POW2.is_power_of_two());
    }

    #[test]
    fn test_padded_signals_still_show_their_version_to_older_members() {
        // Older versions parse `v` with serde_json, which allows trailing whitespace.
        let padded = encode_signal(&frame(RelaySignal::Presence), PROTOCOL_VERSION).unwrap();
        assert_eq!(decode_signal(&padded, PROTOCOL_VERSION - 1), DecodedSignal::OtherVersion(PROTOCOL_VERSION));
    }

    #[test]
    fn test_other_versions_are_reported_without_parsing_their_payload() {
        // A future version may send a payload this one cannot parse; the version still reads.
        let future = br#"{"v":9,"payload":{"kind":"Teleport","content":{"to":"b"}}}"#;
        assert_eq!(decode_signal(future, 4), DecodedSignal::OtherVersion(9));
        let older = encode_signal(&frame(RelaySignal::Presence), 3).unwrap();
        assert_eq!(decode_signal(&older, 4), DecodedSignal::OtherVersion(3));
        let unknown_payload = br#"{"v":4,"payload":{"kind":"Teleport"}}"#;
        assert_eq!(decode_signal(unknown_payload, 4), DecodedSignal::Invalid);
        // Unversioned signals (bare payloads, before version 1) are not mistaken for anything.
        let bare = serde_json::to_vec(&RelaySignal::Presence).unwrap();
        assert_eq!(decode_signal(&bare, 4), DecodedSignal::Invalid);
    }
}
