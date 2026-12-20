//! Voice through a mutual member (`protocol::relay_voice`): two members in voice without a
//! direct link still hear each other. Our microphone is encoded here (WebCodecs Opus, fed
//! by the voice recorder's AudioWorklet tap), every frame sealed to the listener's session
//! key and handed to a member both of us are linked with, which passes it on unread. What
//! arrives is decoded into a `MediaStream` and played like any member's voice (speaker
//! choice, mute, speaking ring and captions all work on it). Voice only: camera and screen
//! still need a direct link.

use super::RoomSession;
use crate::media;
use js_sys::{Array, Float32Array, Function, Object, Reflect, Uint8Array};
use protocol::relay_voice::{
    is_fresh, mark_forwarded, open_voice, read_header, seal_voice, voice_key, ForwardBudget, Replay, BITRATE, SAMPLE_RATE,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{window, AudioContext, AudioWorkletNode, MediaStream, MediaStreamAudioSourceNode};

/// A frame is scheduled this far ahead when a voice starts or ran dry, so late packets
/// still fit in; one that would play later than `MAX_AHEAD_S` is dropped instead.
const LEAD_S: f64 = 0.08;
const MAX_AHEAD_S: f64 = 0.6;
/// Blocks waiting in the encoder beyond this are skipped (a tab that can't keep up).
const MAX_ENCODE_QUEUE: f64 = 8.0;

/// A member we exchange relayed voice with.
struct Target {
    member: String,
    /// The mutual member our frames go through.
    via: String,
    send_key: [u8; 32],
    recv_key: [u8; 32],
}

/// Our microphone, tapped and encoded.
struct Capture {
    ctx: AudioContext,
    source: MediaStreamAudioSourceNode,
    node: AudioWorkletNode,
    encoder: JsValue,
    track_id: String,
    _on_block: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _on_chunk: Closure<dyn FnMut(JsValue, JsValue)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
}

impl Capture {
    fn close(self) {
        if let Ok(port) = self.node.port() {
            port.set_onmessage(None);
            let _ = port.post_message(&JsValue::NULL);
        }
        let _ = self.source.disconnect();
        let _ = self.node.disconnect();
        let _ = call(&self.encoder, "close", &[]);
        let _ = self.ctx.close();
    }
}

/// One member's voice arriving through another.
struct Voice {
    decoder: JsValue,
    replay: Replay,
    /// The last frame decoded: an older one of the same stream arrives too late to play.
    last: Option<([u8; 8], u32)>,
    _on_frame: Closure<dyn FnMut(JsValue)>,
    _on_error: Closure<dyn FnMut(JsValue)>,
}

#[derive(Default)]
pub(super) struct RelayVoice {
    /// This session's stream id (random) and the next frame's number.
    stream: Cell<Option<[u8; 8]>>,
    seq: Cell<u32>,
    targets: RefCell<Vec<Target>>,
    capture: RefCell<Option<Capture>>,
    starting: Cell<bool>,
    playback: RefCell<Option<AudioContext>>,
    voices: RefCell<HashMap<String, Voice>>,
    budgets: RefCell<HashMap<String, ForwardBudget>>,
    sent: Cell<u32>,
    forwarded: Cell<u32>,
    received: Cell<u32>,
    played: Rc<Cell<u32>>,
}

fn global(name: &str) -> Option<Function> {
    Reflect::get(window()?.as_ref(), &name.into()).ok()?.dyn_into().ok()
}

fn call(target: &JsValue, method: &str, args: &[&JsValue]) -> Result<JsValue, JsValue> {
    let function: Function = Reflect::get(target, &method.into())?.dyn_into()?;
    function.apply(target, &args.iter().copied().collect::<Array>())
}

fn construct(name: &str, arg: &JsValue) -> Result<JsValue, JsValue> {
    let ctor = global(name).ok_or(JsValue::NULL)?;
    Reflect::construct(&ctor, &Array::of1(arg)).map(Into::into)
}

fn object(fields: &[(&str, JsValue)]) -> JsValue {
    let object = Object::new();
    for (key, value) in fields {
        let _ = Reflect::set(&object, &(*key).into(), value);
    }
    object.into()
}

fn number(target: &JsValue, key: &str) -> f64 {
    Reflect::get(target, &key.into()).ok().and_then(|v| v.as_f64()).unwrap_or(0.0)
}

/// Whether this browser can encode and decode voice itself (WebCodecs audio).
pub(super) fn supported() -> bool {
    ["AudioEncoder", "AudioDecoder", "AudioData", "EncodedAudioChunk"].iter().all(|name| global(name).is_some())
}

/// An `AudioContext` at the codec's rate.
fn audio_context() -> Option<AudioContext> {
    let ctx: AudioContext = construct("AudioContext", &object(&[("sampleRate", SAMPLE_RATE.into())])).ok()?.unchecked_into();
    let _ = ctx.resume();
    Some(ctx)
}

impl RoomSession {
    /// Whom we exchange relayed voice with right now: every member in a voice seat (as we
    /// are) that announced it can, that we have no open link with, and that some member we
    /// are linked with reports a link to. Starts and stops our encoder and their decoders.
    pub(super) fn sync_relay_voice(&self) {
        let relay = &self.inner.relay_voice;
        let me = self.inner.me.as_str();
        let mut targets: Vec<Target> = Vec::new();
        if !self.is_wiped() && supported() && self.in_voice_seat(me) {
            let old = relay.targets.take();
            let candidates: Vec<String> = {
                let present = self.inner.present.borrow();
                self.relay_capable()
                    .into_iter()
                    .filter(|pk| pk != me && present.contains(pk) && self.in_voice_seat(pk))
                    .collect()
            };
            let links = self.inner.links.borrow();
            let roster = self.inner.roster.borrow();
            for member in candidates {
                if links.get(&member).is_some_and(|l| l.is_open()) {
                    continue;
                }
                let Some(via) = links.iter().filter(|(n, l)| l.is_open() && roster.linked(n, &member)).map(|(n, _)| n.clone()).min()
                else {
                    continue;
                };
                let keys = old.iter().find(|t| t.member == member).map(|t| (t.send_key, t.recv_key)).or_else(|| {
                    let shared = self.inner.identity.shared_key(&member).ok()?;
                    Some((voice_key(&shared, me), voice_key(&shared, &member)))
                });
                if let Some((send_key, recv_key)) = keys {
                    targets.push(Target { member, via, send_key, recv_key });
                }
            }
        }
        // Voices we no longer take: the element goes too, unless a direct link now feeds it.
        let gone: Vec<String> =
            relay.voices.borrow().keys().filter(|pk| !targets.iter().any(|t| &t.member == *pk)).cloned().collect();
        for member in gone {
            self.drop_relayed_voice(&member);
        }
        let wanted = !targets.is_empty();
        *relay.targets.borrow_mut() = targets;
        if wanted {
            self.ensure_voice_capture();
        } else {
            self.stop_voice_capture();
        }
    }

    /// The members whose voice reaches us (and ours them) through another member.
    pub(super) fn relayed_voice_members(&self) -> Vec<String> {
        self.inner.relay_voice.targets.borrow().iter().map(|t| t.member.clone()).collect()
    }

    fn drop_relayed_voice(&self, member: &str) {
        let Some(voice) = self.inner.relay_voice.voices.borrow_mut().remove(member) else {
            return;
        };
        let _ = call(&voice.decoder, "close", &[]);
        if !self.inner.links.borrow().get(member).is_some_and(|l| l.is_open()) {
            media::remove_remote_audio(member);
            self.unwatch_speaking(member);
        }
    }

    fn stop_voice_capture(&self) {
        if let Some(capture) = self.inner.relay_voice.capture.borrow_mut().take() {
            capture.close();
        }
    }

    /// Everything relayed voice holds (leaving voice, leaving the room).
    pub(super) fn close_relay_voice(&self) {
        let relay = &self.inner.relay_voice;
        relay.targets.borrow_mut().clear();
        self.stop_voice_capture();
        let members: Vec<String> = relay.voices.borrow().keys().cloned().collect();
        for member in members {
            self.drop_relayed_voice(&member);
        }
        if let Some(ctx) = relay.playback.borrow_mut().take() {
            let _ = ctx.close();
        }
        relay.budgets.borrow_mut().clear();
    }

    /// Tap and encode the microphone we hold now (again after a microphone change).
    fn ensure_voice_capture(&self) {
        let relay = &self.inner.relay_voice;
        let Some(track) = self.local_track("audio") else {
            self.stop_voice_capture();
            return;
        };
        if relay.capture.borrow().as_ref().is_some_and(|c| c.track_id == track.id()) || relay.starting.get() {
            return;
        }
        self.stop_voice_capture();
        relay.starting.set(true);
        let s = self.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let started = s.start_voice_capture(track).await;
            s.inner.relay_voice.starting.set(false);
            match started {
                // Left voice, or the last such member did, while it started.
                Ok(capture) if s.inner.relay_voice.targets.borrow().is_empty() => capture.close(),
                Ok(capture) => *s.inner.relay_voice.capture.borrow_mut() = Some(capture),
                Err(err) => log::warn!("Voice through another member: no encoder ({:?})", err),
            }
        });
    }

    async fn start_voice_capture(&self, track: web_sys::MediaStreamTrack) -> Result<Capture, JsValue> {
        let ctx = audio_context().ok_or(JsValue::NULL)?;
        if let Err(err) = crate::recorder::add_tap_module(&ctx).await {
            let _ = ctx.close();
            return Err(err);
        }
        let s = self.clone();
        let on_chunk = Closure::<dyn FnMut(JsValue, JsValue)>::new(move |chunk: JsValue, _meta: JsValue| {
            let frame = Uint8Array::new_with_length(number(&chunk, "byteLength") as u32);
            if call(&chunk, "copyTo", &[&frame]).is_ok() {
                s.send_voice_frame(&frame.to_vec());
            }
        });
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |err: JsValue| log::warn!("Voice encoder: {:?}", err));
        let built = (|| {
            let encoder = construct("AudioEncoder", &object(&[("output", on_chunk.as_ref().clone()), ("error", on_error.as_ref().clone())]))?;
            call(
                &encoder,
                "configure",
                &[&object(&[
                    ("codec", "opus".into()),
                    ("sampleRate", SAMPLE_RATE.into()),
                    ("numberOfChannels", 1.into()),
                    ("bitrate", BITRATE.into()),
                ])],
            )?;
            let stream = MediaStream::new_with_tracks(&Array::of1(&track))?;
            let source = ctx.create_media_stream_source(&stream)?;
            let node = AudioWorkletNode::new(&ctx, crate::recorder::TAP_NAME)?;
            source.connect_with_audio_node(&node)?;
            // Its output is silence; connected so the browser keeps running it.
            node.connect_with_audio_node(&ctx.destination())?;
            Ok::<_, JsValue>((encoder, source, node))
        })();
        let (encoder, source, node) = match built {
            Ok(parts) => parts,
            Err(err) => {
                let _ = ctx.close();
                return Err(err);
            }
        };
        let s = self.clone();
        let rate = ctx.sample_rate() as f64;
        let feed = encoder.clone();
        let mut clock_us = 0.0;
        let on_block = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |ev: web_sys::MessageEvent| {
            let Ok(block) = ev.data().dyn_into::<Float32Array>() else {
                return;
            };
            let frames = block.length();
            let timestamp = clock_us;
            clock_us += frames as f64 / rate * 1_000_000.0;
            // Nothing is encoded while muted, or while nobody needs it.
            if frames == 0 || s.my_voice().mic_muted || s.inner.relay_voice.targets.borrow().is_empty() {
                return;
            }
            if number(&feed, "encodeQueueSize") > MAX_ENCODE_QUEUE {
                return;
            }
            let init = object(&[
                ("format", "f32-planar".into()),
                ("sampleRate", rate.into()),
                ("numberOfFrames", frames.into()),
                ("numberOfChannels", 1.into()),
                ("timestamp", timestamp.into()),
                ("data", block.into()),
            ]);
            if let Ok(data) = construct("AudioData", &init) {
                let _ = call(&feed, "encode", &[&data]);
                let _ = call(&data, "close", &[]);
            }
        });
        node.port()?.set_onmessage(Some(on_block.as_ref().unchecked_ref()));
        Ok(Capture { ctx, source, node, encoder, track_id: track.id(), _on_block: on_block, _on_chunk: on_chunk, _on_error: on_error })
    }

    /// One encoded frame of our voice: sealed for each member that needs it, handed to the
    /// member between us.
    fn send_voice_frame(&self, frame: &[u8]) {
        let relay = &self.inner.relay_voice;
        let stream = relay.stream.get().unwrap_or_else(|| {
            let mut id = [0u8; 8];
            id.copy_from_slice(&protocol::crypto::generate_key()[..8]);
            relay.stream.set(Some(id));
            id
        });
        let seq = relay.seq.get();
        if seq == u32::MAX {
            return;
        }
        relay.seq.set(seq + 1);
        let now = js_sys::Date::now() as u64;
        let links = self.inner.links.borrow();
        for target in relay.targets.borrow().iter() {
            let Some(link) = links.get(&target.via).filter(|l| l.is_open()) else {
                continue;
            };
            if let Some(packet) = seal_voice(&target.send_key, &self.inner.me, &target.member, stream, seq, now, frame) {
                if link.send_voice(&packet) {
                    relay.sent.set(relay.sent.get().wrapping_add(1));
                }
            }
        }
    }

    /// A packet on a link's voice channel: ours to play, or one to pass on to the member it
    /// names. Only its author's own link may hand us a packet to pass on, only between two
    /// members in voice, once (the mark), and within the author's budget.
    pub(super) fn on_voice_packet(&self, remote: &str, mut packet: Vec<u8>) {
        if self.is_wiped() {
            return;
        }
        let Some(header) = read_header(&packet) else {
            return;
        };
        let relay = &self.inner.relay_voice;
        if header.to == self.inner.me {
            if header.forwarded && header.from != self.inner.me {
                self.play_voice_packet(&header.from, header.stream, header.seq, &packet);
            }
            return;
        }
        if header.forwarded || header.from != remote || header.from == header.to {
            return;
        }
        if !self.in_voice_seat(&header.from) || !self.in_voice_seat(&header.to) {
            return;
        }
        let Some(link) = self.inner.links.borrow().get(&header.to).filter(|l| l.is_open()).cloned() else {
            return;
        };
        let now = js_sys::Date::now();
        if !relay.budgets.borrow_mut().entry(header.from).or_insert_with(|| ForwardBudget::new(now)).allow(now) {
            return;
        }
        mark_forwarded(&mut packet);
        if link.send_voice(&packet) {
            relay.forwarded.set(relay.forwarded.get().wrapping_add(1));
        }
    }

    fn play_voice_packet(&self, from: &str, stream: [u8; 8], seq: u32, packet: &[u8]) {
        let relay = &self.inner.relay_voice;
        // Only from a member we expect it from: in voice, no direct link.
        let Some(key) = relay.targets.borrow().iter().find(|t| t.member == from).map(|t| t.recv_key) else {
            return;
        };
        let Some((sent_ms, frame)) = open_voice(&key, packet) else {
            return;
        };
        if !is_fresh(sent_ms, js_sys::Date::now() as u64) {
            return;
        }
        if relay.voices.borrow().get(from).is_some_and(|v| Reflect::get(&v.decoder, &"state".into()).ok().and_then(|s| s.as_string()).as_deref() == Some("closed")) {
            self.drop_relayed_voice(from);
        }
        if !relay.voices.borrow().contains_key(from) {
            match self.open_voice_decoder(from) {
                Some(voice) => {
                    relay.voices.borrow_mut().insert(from.to_string(), voice);
                }
                None => return,
            }
        }
        let mut voices = relay.voices.borrow_mut();
        let Some(voice) = voices.get_mut(from) else {
            return;
        };
        if !voice.replay.accept(stream, seq) {
            return;
        }
        relay.received.set(relay.received.get().wrapping_add(1));
        if voice.last.is_some_and(|(last_stream, last_seq)| last_stream == stream && seq < last_seq) {
            return;
        }
        voice.last = Some((stream, seq));
        let init = object(&[
            ("type", "key".into()),
            ("timestamp", (seq as f64 * 20_000.0).into()),
            ("data", Uint8Array::from(frame.as_slice()).into()),
        ]);
        if let Ok(chunk) = construct("EncodedAudioChunk", &init) {
            let _ = call(&voice.decoder, "decode", &[&chunk]);
        }
    }

    /// A decoder for `member`'s voice, its output scheduled into a stream of its own that
    /// plays through that member's `<audio>` like a direct one.
    fn open_voice_decoder(&self, member: &str) -> Option<Voice> {
        let relay = &self.inner.relay_voice;
        if relay.playback.borrow().is_none() {
            *relay.playback.borrow_mut() = audio_context();
        }
        let ctx = relay.playback.borrow().clone()?;
        let _ = ctx.resume();
        let destination = ctx.create_media_stream_destination().ok()?;
        let stream = destination.stream();
        let played = relay.played.clone();
        let out = ctx.clone();
        let mut next_at = 0.0f64;
        let on_frame = Closure::<dyn FnMut(JsValue)>::new(move |data: JsValue| {
            let frames = number(&data, "numberOfFrames") as u32;
            let rate = number(&data, "sampleRate") as f32;
            let samples = Float32Array::new_with_length(frames);
            let copied = call(&data, "copyTo", &[&samples, &object(&[("planeIndex", 0.into()), ("format", "f32-planar".into())])]);
            let _ = call(&data, "close", &[]);
            if copied.is_err() || frames == 0 {
                return;
            }
            let now = out.current_time();
            if next_at < now + 0.01 {
                next_at = now + LEAD_S;
            } else if next_at > now + MAX_AHEAD_S {
                return;
            }
            let (Ok(buffer), Ok(source)) = (out.create_buffer(1, frames, rate), out.create_buffer_source()) else {
                return;
            };
            if buffer.copy_to_channel(&samples.to_vec(), 0).is_err() {
                return;
            }
            source.set_buffer(Some(&buffer));
            if source.connect_with_audio_node(&destination).is_ok() && source.start_with_when(next_at).is_ok() {
                next_at += frames as f64 / rate as f64;
                played.set(played.get().wrapping_add(1));
            }
        });
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |err: JsValue| log::warn!("Voice decoder: {:?}", err));
        let decoder =
            construct("AudioDecoder", &object(&[("output", on_frame.as_ref().clone()), ("error", on_error.as_ref().clone())])).ok()?;
        call(
            &decoder,
            "configure",
            &[&object(&[("codec", "opus".into()), ("sampleRate", SAMPLE_RATE.into()), ("numberOfChannels", 1.into())])],
        )
        .ok()?;
        self.play_member_audio(member, &stream);
        Some(Voice { decoder, replay: Replay::default(), last: None, _on_frame: on_frame, _on_error: on_error })
    }

    #[cfg(feature = "e2e-hooks")]
    pub(super) fn relay_voice_stats(&self) -> JsValue {
        let relay = &self.inner.relay_voice;
        object(&[
            ("supported", supported().into()),
            ("sent", relay.sent.get().into()),
            ("forwarded", relay.forwarded.get().into()),
            ("received", relay.received.get().into()),
            ("played", relay.played.get().into()),
            ("targets", self.relayed_voice_members().into_iter().map(JsValue::from).collect::<Array>().into()),
        ])
    }
}
