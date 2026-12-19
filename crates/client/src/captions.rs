//! Local captions: what members say in voice, and what a voice message says, written out by
//! a speech model that runs in this tab (the `captions` crate, a Web Worker). The audio never
//! leaves the tab for it, the text is shown and kept in RAM only, and nothing is sent to the
//! room: each member who wants captions makes their own.
//!
//! The model (a quantized Whisper "tiny", about 40 MB) comes from the site's own
//! `./models/whisper-tiny.gguf` when the host put one there, or from a file the person
//! picks. No other server is ever asked.

use crate::i18n::{t, Language};
use crate::state::MemberUi;
use crate::voice_mp3::Resampler;
use leptos::prelude::*;
use std::collections::{HashMap, VecDeque};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{window, AudioContext, AudioWorkletNode, HtmlAudioElement, MediaStreamAudioSourceNode, Worker};

/// What the speech model takes.
pub const RATE: u32 = 16_000;
/// Where a host offers the model (relative, like every asset).
const HOST_MODEL_URL: &str = "./models/whisper-tiny.gguf";
/// The worker Trunk builds from the `captions` crate.
const WORKER_URL: &str = "./captions-worker_loader.js";
/// Smaller than this is not a speech model (an error page, a wrong file).
const MIN_MODEL_BYTES: f64 = 1_000_000.0;
/// Larger than this is not the small model this was built for.
const MAX_MODEL_BYTES: f64 = 200_000_000.0;
/// Lines shown at once, and for how long after they were said.
const MAX_LINES: usize = 3;
const LINE_MS: f64 = 12_000.0;
/// Stretches of live speech waiting for the model: past this the oldest is dropped (the
/// model can't keep up; late captions are worth less than current ones).
const MAX_LIVE_WAITING: usize = 3;
/// The model's window, for voice messages.
const WINDOW_SAMPLES: usize = 30 * RATE as usize;
/// Languages offered in the picker ("" = let the model judge).
pub const LANGUAGE_CHOICES: [(&str, &str); 11] = [
    ("", ""),
    ("en", "English"),
    ("zh", "中文"),
    ("hi", "हिन्दी"),
    ("es", "Español"),
    ("fr", "Français"),
    ("ar", "العربية"),
    ("bn", "বাংলা"),
    ("pt", "Português"),
    ("ru", "Русский"),
    ("de", "Deutsch"),
];

// ---- Speech segments (pure) -------------------------------------------------------------

/// One frame of level detection: 20 ms.
const FRAME: usize = RATE as usize / 50;
/// A frame this loud starts a stretch of speech; one below `QUIET_RMS` counts as a pause.
const START_RMS: f32 = 0.012;
const QUIET_RMS: f32 = 0.006;
/// Sound kept from before the first loud frame (a word's soft start).
const PRE_ROLL_FRAMES: usize = 15;
/// A pause this long ends the stretch.
const END_PAUSE_FRAMES: usize = 45;
/// Past `SOFT_FRAMES` a shorter pause is enough, and at `MAX_FRAMES` it is cut anyway.
const SOFT_FRAMES: usize = 6 * 50;
const SOFT_PAUSE_FRAMES: usize = 15;
const MAX_FRAMES: usize = 14 * 50;
/// Less loud sound than this in a stretch is a click or a cough: dropped.
const MIN_LOUD_FRAMES: usize = 10;

fn rms(frame: &[f32]) -> f32 {
    (frame.iter().map(|s| s * s).sum::<f32>() / frame.len().max(1) as f32).sqrt()
}

/// Cuts a member's audio into stretches of speech, by level: each is handed to the model
/// once the speaker pauses.
#[derive(Default)]
pub struct Segmenter {
    /// Samples not yet making a whole frame.
    pending: Vec<f32>,
    /// The last quiet frames, kept as the next stretch's start.
    pre_roll: VecDeque<Vec<f32>>,
    /// The stretch being collected.
    speech: Vec<f32>,
    speaking: bool,
    frames: usize,
    loud_frames: usize,
    quiet_run: usize,
}

impl Segmenter {
    /// Take `samples` (16 kHz mono); returns the stretches of speech that ended in them.
    pub fn push(&mut self, samples: &[f32]) -> Vec<Vec<f32>> {
        let mut done = Vec::new();
        self.pending.extend_from_slice(samples);
        let whole = self.pending.len() / FRAME * FRAME;
        let frames: Vec<f32> = self.pending.drain(..whole).collect();
        for frame in frames.chunks_exact(FRAME) {
            let level = rms(frame);
            if !self.speaking {
                if level >= START_RMS {
                    self.speaking = true;
                    self.speech = self.pre_roll.drain(..).flatten().collect();
                    self.speech.extend_from_slice(frame);
                    self.frames = 1;
                    self.loud_frames = 1;
                    self.quiet_run = 0;
                } else {
                    self.pre_roll.push_back(frame.to_vec());
                    if self.pre_roll.len() > PRE_ROLL_FRAMES {
                        self.pre_roll.pop_front();
                    }
                }
                continue;
            }
            self.speech.extend_from_slice(frame);
            self.frames += 1;
            if level >= START_RMS {
                self.loud_frames += 1;
            }
            self.quiet_run = if level < QUIET_RMS { self.quiet_run + 1 } else { 0 };
            let pause = if self.frames >= SOFT_FRAMES { SOFT_PAUSE_FRAMES } else { END_PAUSE_FRAMES };
            if self.quiet_run >= pause || self.frames >= MAX_FRAMES {
                done.extend(self.end());
            }
        }
        done
    }

    /// The stretch so far, if it holds enough sound (the speaker left, captions turned off).
    pub fn end(&mut self) -> Option<Vec<f32>> {
        let speech = std::mem::take(&mut self.speech);
        let enough = self.speaking && self.loud_frames >= MIN_LOUD_FRAMES;
        self.speaking = false;
        self.frames = 0;
        self.loud_frames = 0;
        self.quiet_run = 0;
        enough.then_some(speech)
    }
}

/// Where to cut a long recording into the model's windows: at the quietest 20 ms of each
/// window's last five seconds, so a cut rarely lands inside a word.
pub fn split_windows(samples: &[f32]) -> Vec<std::ops::Range<usize>> {
    let mut windows = Vec::new();
    let mut start = 0;
    while samples.len() - start > WINDOW_SAMPLES {
        let search_from = start + WINDOW_SAMPLES - 5 * RATE as usize;
        let mut cut = start + WINDOW_SAMPLES;
        let mut quietest = f32::MAX;
        let mut at = search_from;
        while at + FRAME <= start + WINDOW_SAMPLES {
            let level = rms(&samples[at..at + FRAME]);
            if level < quietest {
                quietest = level;
                cut = at + FRAME / 2;
            }
            at += FRAME;
        }
        windows.push(start..cut);
        start = cut;
    }
    if start < samples.len() {
        windows.push(start..samples.len());
    }
    windows
}

/// What the model wrote, made fit to show: nothing for the sounds it describes instead of
/// transcribing ("[BLANK_AUDIO]", "(music)", "♪").
pub fn clean_caption(text: &str) -> Option<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut kept = String::new();
    let mut depth = 0usize;
    for ch in text.chars() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            '♪' | '♫' => {}
            _ if depth == 0 => kept.push(ch),
            _ => {}
        }
    }
    let kept = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    kept.chars().any(char::is_alphanumeric).then_some(kept)
}

// ---- State ------------------------------------------------------------------------------

/// The speech model in this tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelState {
    /// Not loaded: captions need it first.
    None,
    Loading,
    Ready,
    /// Loading failed, with why.
    Failed(String),
}

/// One caption on screen.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub key: u32,
    pub pubkey: String,
    pub text: String,
    pub at: f64,
}

/// A voice message written out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub working: bool,
    pub failed: bool,
}

enum JobKind {
    Live { pubkey: String },
    Voice { file_id: String, last: bool },
}

struct Job {
    id: u32,
    samples: Vec<f32>,
    kind: JobKind,
}

/// The worker and what waits for it: one stretch at a time.
struct Link {
    worker: Worker,
    queue: VecDeque<Job>,
    running: Option<Job>,
    next_id: u32,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
}

/// One member's audio being listened to.
struct Heard {
    stream_id: String,
    source: MediaStreamAudioSourceNode,
    node: AudioWorkletNode,
    resampler: Resampler,
    segmenter: Segmenter,
    _on_block: Closure<dyn FnMut(web_sys::MessageEvent)>,
}

/// Live captions running: every member's incoming audio, tapped.
struct Tap {
    ctx: AudioContext,
    members: HashMap<String, Heard>,
    interval: i32,
    _tick: Closure<dyn FnMut()>,
}

/// App-level (RAM only): kept across rekeys like the audio settings, gone on reload.
#[derive(Clone, Copy)]
pub struct Captions {
    pub model: RwSignal<ModelState>,
    /// Live captions are on.
    pub live: RwSignal<bool>,
    pub lines: RwSignal<Vec<Line>>,
    /// The language spoken ("" = the model judges).
    pub language: RwSignal<String>,
    pub dialog: RwSignal<bool>,
    /// Whether this site offers the model (`None` until asked).
    pub host_model: RwSignal<Option<bool>>,
    /// Voice messages written out, by file id.
    pub transcripts: RwSignal<HashMap<String, Transcript>>,
    /// Turn live captions on once the model is ready (the person asked for them first).
    want_live: RwSignal<bool>,
    link: StoredValue<Option<Link>, LocalStorage>,
    tap: StoredValue<Option<Tap>, LocalStorage>,
    next_line: StoredValue<u32>,
}

fn field(data: &JsValue, key: &str) -> JsValue {
    js_sys::Reflect::get(data, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

fn message(fields: &[(&str, JsValue)]) -> js_sys::Object {
    let object = js_sys::Object::new();
    for (key, value) in fields {
        let _ = js_sys::Reflect::set(&object, &JsValue::from_str(key), value);
    }
    object
}

fn error_text(err: JsValue) -> String {
    err.dyn_ref::<js_sys::Error>().map(|e| String::from(e.message())).or_else(|| err.as_string()).unwrap_or_else(|| "failed".into())
}

impl Captions {
    pub fn new() -> Self {
        Self {
            model: RwSignal::new(ModelState::None),
            live: RwSignal::new(false),
            lines: RwSignal::new(Vec::new()),
            language: RwSignal::new(String::new()),
            dialog: RwSignal::new(false),
            host_model: RwSignal::new(None),
            transcripts: RwSignal::new(HashMap::new()),
            want_live: RwSignal::new(false),
            link: StoredValue::new_local(None),
            tap: StoredValue::new_local(None),
            next_line: StoredValue::new(0),
        }
    }

    /// The 💬 button: on, off, or the dialog when the model isn't there yet.
    pub fn toggle_live(self) {
        if self.live.get_untracked() {
            self.stop_live();
        } else if self.model.get_untracked() == ModelState::Ready {
            self.start_live();
        } else {
            self.want_live.set(true);
            self.open_dialog();
        }
    }

    pub fn open_dialog(self) {
        self.dialog.set(true);
        if self.host_model.get_untracked().is_none() {
            spawn_local(async move {
                let offered = host_offers_model().await;
                self.host_model.set(Some(offered));
            });
        }
    }

    // ---- The model ------------------------------------------------------------------

    /// Fetch the model from this site (asked for by the person's click; the request names
    /// nothing of the room).
    pub fn load_from_host(self) {
        if self.model.get_untracked() == ModelState::Loading {
            return;
        }
        self.model.set(ModelState::Loading);
        spawn_local(async move {
            match fetch_bytes(HOST_MODEL_URL).await {
                Ok(bytes) => self.load_bytes(bytes),
                Err(reason) => self.model.set(ModelState::Failed(reason)),
            }
        });
    }

    /// Use a model file the person picked from their disk.
    pub fn load_from_file(self, file: web_sys::File) {
        if self.model.get_untracked() == ModelState::Loading {
            return;
        }
        self.model.set(ModelState::Loading);
        spawn_local(async move {
            match JsFuture::from(file.array_buffer()).await {
                Ok(buffer) => self.load_bytes(js_sys::Uint8Array::new(&buffer)),
                Err(err) => self.model.set(ModelState::Failed(error_text(err))),
            }
        });
    }

    fn load_bytes(self, bytes: js_sys::Uint8Array) {
        let size = f64::from(bytes.length());
        let magic = bytes.subarray(0, 4).to_vec();
        if !(MIN_MODEL_BYTES..=MAX_MODEL_BYTES).contains(&size) || magic != b"GGUF" {
            self.model.set(ModelState::Failed("not a speech model file".into()));
            return;
        }
        // Dropping a previous model also stops live captions: keep what was asked for.
        let want_live = self.want_live.get_untracked();
        self.unload();
        self.want_live.set(want_live);
        self.model.set(ModelState::Loading);
        let worker = match Worker::new(WORKER_URL) {
            Ok(worker) => worker,
            Err(err) => {
                self.model.set(ModelState::Failed(error_text(err)));
                return;
            }
        };
        let weights = send_wrapper::SendWrapper::new(std::cell::RefCell::new(Some(bytes)));
        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |ev: web_sys::MessageEvent| {
            let data = ev.data();
            match field(&data, "kind").as_string().unwrap_or_default().as_str() {
                // The worker listens: hand it the model (moved, not copied).
                "started" => {
                    let Some(bytes) = weights.borrow_mut().take() else {
                        return;
                    };
                    self.link.with_value(|link| {
                        if let Some(link) = link {
                            let load = message(&[("kind", "load".into()), ("weights", bytes.clone().into())]);
                            let _ = link.worker.post_message_with_transfer(&load, &js_sys::Array::of1(&bytes.buffer()));
                        }
                    });
                }
                "loaded" => {
                    self.model.set(ModelState::Ready);
                    if self.want_live.get_untracked() {
                        self.want_live.set(false);
                        self.start_live();
                    }
                }
                "text" => self.on_result(field(&data, "id").as_f64(), Ok(field(&data, "text").as_string().unwrap_or_default())),
                "error" => {
                    let reason = field(&data, "message").as_string().unwrap_or_default();
                    match field(&data, "id").as_f64() {
                        Some(id) => self.on_result(Some(id), Err(reason)),
                        None => {
                            self.unload();
                            self.model.set(ModelState::Failed(reason));
                        }
                    }
                }
                _ => {}
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        let on_error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            if self.model.get_untracked() == ModelState::Loading {
                self.unload();
                self.model.set(ModelState::Failed("the captions worker did not start".into()));
            }
        });
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_error.forget();
        self.link.set_value(Some(Link { worker, queue: VecDeque::new(), running: None, next_id: 0, _on_message: on_message }));
    }

    /// Drop the model and everything waiting for it.
    pub fn unload(self) {
        self.stop_live();
        let link = self.link.try_update_value(|link| link.take()).flatten();
        if let Some(link) = link {
            link.worker.set_onmessage(None);
            link.worker.terminate();
        }
        self.model.set(ModelState::None);
        self.transcripts.update(|all| all.retain(|_, t| !t.working));
    }

    // ---- Jobs -----------------------------------------------------------------------

    fn enqueue(self, samples: Vec<f32>, kind: JobKind) {
        self.link.update_value(|link| {
            let Some(link) = link else {
                return;
            };
            if matches!(kind, JobKind::Live { .. }) {
                let waiting = link.queue.iter().filter(|j| matches!(j.kind, JobKind::Live { .. })).count();
                if waiting >= MAX_LIVE_WAITING {
                    if let Some(oldest) = link.queue.iter().position(|j| matches!(j.kind, JobKind::Live { .. })) {
                        link.queue.remove(oldest);
                    }
                }
            }
            link.next_id += 1;
            link.queue.push_back(Job { id: link.next_id, samples, kind });
        });
        self.pump();
    }

    /// Hand the worker its next stretch: live speech before voice messages.
    fn pump(self) {
        let language = self.language.get_untracked();
        self.link.update_value(|link| {
            let Some(link) = link else {
                return;
            };
            if link.running.is_some() {
                return;
            }
            let next = link.queue.iter().position(|j| matches!(j.kind, JobKind::Live { .. })).or(if link.queue.is_empty() { None } else { Some(0) });
            let Some(mut job) = next.and_then(|i| link.queue.remove(i)) else {
                return;
            };
            let samples = js_sys::Float32Array::from(job.samples.as_slice());
            job.samples = Vec::new();
            let request = message(&[
                ("kind", "transcribe".into()),
                ("id", f64::from(job.id).into()),
                ("samples", samples.clone().into()),
                ("language", if language.is_empty() { JsValue::NULL } else { language.as_str().into() }),
            ]);
            let _ = link.worker.post_message_with_transfer(&request, &js_sys::Array::of1(&samples.buffer()));
            link.running = Some(job);
        });
    }

    fn on_result(self, id: Option<f64>, result: Result<String, String>) {
        let job = self.link.try_update_value(|link| {
            let link = link.as_mut()?;
            if link.running.as_ref().map(|j| f64::from(j.id)) != id {
                return None;
            }
            link.running.take()
        });
        if let Some(job) = job.flatten() {
            match job.kind {
                JobKind::Live { pubkey } => {
                    if let Some(text) = result.ok().and_then(|text| clean_caption(&text)) {
                        let key = self.next_line.try_update_value(|n| {
                            *n += 1;
                            *n
                        });
                        self.lines.update(|lines| {
                            lines.push(Line { key: key.unwrap_or(0), pubkey, text, at: js_sys::Date::now() });
                            let extra = lines.len().saturating_sub(MAX_LINES);
                            lines.drain(..extra);
                        });
                    }
                }
                JobKind::Voice { file_id, last } => self.transcripts.update(|all| {
                    let Some(entry) = all.get_mut(&file_id) else {
                        return;
                    };
                    match result {
                        Ok(text) => {
                            if let Some(text) = clean_caption(&text) {
                                if !entry.text.is_empty() {
                                    entry.text.push(' ');
                                }
                                entry.text.push_str(&text);
                            }
                            if last {
                                entry.working = false;
                            }
                        }
                        Err(_) => {
                            entry.working = false;
                            entry.failed = true;
                        }
                    }
                }),
            }
        }
        self.pump();
    }

    // ---- Voice messages -------------------------------------------------------------

    /// Write out the voice message `file_id`, whose audio this tab holds at `url` (a `blob:`
    /// address of its own).
    pub fn transcribe_voice(self, file_id: String, url: String) {
        if self.model.get_untracked() != ModelState::Ready {
            self.open_dialog();
            return;
        }
        if self.transcripts.with_untracked(|all| all.get(&file_id).is_some_and(|t| t.working || (!t.failed && !t.text.is_empty()))) {
            return;
        }
        self.transcripts.update(|all| {
            all.insert(file_id.clone(), Transcript { working: true, ..Default::default() });
        });
        spawn_local(async move {
            let samples = match decode_speech(&url).await {
                Ok(samples) => samples,
                Err(_) => {
                    self.transcripts.update(|all| {
                        all.insert(file_id, Transcript { failed: true, ..Default::default() });
                    });
                    return;
                }
            };
            // Withdrawn, wiped or the model dropped while decoding.
            if !self.transcripts.with_untracked(|all| all.contains_key(&file_id)) {
                return;
            }
            let windows = split_windows(&samples);
            if windows.is_empty() {
                self.transcripts.update(|all| {
                    all.insert(file_id, Transcript::default());
                });
                return;
            }
            let count = windows.len();
            for (i, window) in windows.into_iter().enumerate() {
                self.enqueue(samples[window].to_vec(), JobKind::Voice { file_id: file_id.clone(), last: i + 1 == count });
            }
        });
    }

    // ---- Live captions --------------------------------------------------------------

    /// Start listening to every member's incoming audio. Call from a click: the audio
    /// context needs one.
    fn start_live(self) {
        if self.tap.with_value(|tap| tap.is_some()) {
            return;
        }
        let Ok(ctx) = AudioContext::new() else {
            return;
        };
        let _ = ctx.resume();
        self.live.set(true);
        let tick = Closure::<dyn FnMut()>::new(move || self.reconcile());
        let interval = window()
            .and_then(|w| w.set_interval_with_callback_and_timeout_and_arguments_0(tick.as_ref().unchecked_ref(), 1000).ok())
            .unwrap_or(0);
        let module_ctx = ctx.clone();
        self.tap.set_value(Some(Tap { ctx, members: HashMap::new(), interval, _tick: tick }));
        spawn_local(async move {
            if crate::recorder::add_tap_module(&module_ctx).await.is_err() {
                self.stop_live();
                return;
            }
            self.reconcile();
        });
    }

    pub fn stop_live(self) {
        self.live.set(false);
        self.want_live.set(false);
        let tap = self.tap.try_update_value(|tap| tap.take()).flatten();
        if let Some(tap) = tap {
            if let Some(win) = window() {
                win.clear_interval_with_handle(tap.interval);
            }
            for (_, heard) in tap.members {
                release(heard);
            }
            let _ = tap.ctx.close();
        }
        self.lines.set(Vec::new());
        // Live stretches still waiting are no longer wanted.
        self.link.update_value(|link| {
            if let Some(link) = link {
                link.queue.retain(|j| !matches!(j.kind, JobKind::Live { .. }));
            }
        });
    }

    /// Follow the members heard right now (each has a hidden `audio.remote-audio`), and let
    /// old lines go.
    fn reconcile(self) {
        let now = js_sys::Date::now();
        if self.lines.with_untracked(|lines| lines.iter().any(|l| now - l.at > LINE_MS)) {
            self.lines.update(|lines| lines.retain(|l| now - l.at <= LINE_MS));
        }
        let mut playing: HashMap<String, web_sys::MediaStream> = HashMap::new();
        if let Some(list) = window().and_then(|w| w.document()).and_then(|d| d.query_selector_all("audio.remote-audio").ok()) {
            for i in 0..list.length() {
                let Some(audio) = list.get(i).and_then(|n| n.dyn_into::<HtmlAudioElement>().ok()) else {
                    continue;
                };
                if let (Some(pubkey), Some(stream)) = (audio.id().strip_prefix("remote-audio-"), audio.src_object()) {
                    playing.insert(pubkey.to_string(), stream);
                }
            }
        }
        let mut ended = Vec::new();
        self.tap.update_value(|tap| {
            let Some(tap) = tap else {
                return;
            };
            let gone: Vec<String> = tap
                .members
                .iter()
                .filter(|(pubkey, heard)| playing.get(*pubkey).map(|s| s.id()) != Some(heard.stream_id.clone()))
                .map(|(pubkey, _)| pubkey.clone())
                .collect();
            for pubkey in gone {
                if let Some(mut heard) = tap.members.remove(&pubkey) {
                    if let Some(speech) = heard.segmenter.end() {
                        ended.push((pubkey, speech));
                    }
                    release(heard);
                }
            }
            for (pubkey, stream) in playing {
                if tap.members.contains_key(&pubkey) {
                    continue;
                }
                let (Ok(source), Ok(node)) = (tap.ctx.create_media_stream_source(&stream), AudioWorkletNode::new(&tap.ctx, crate::recorder::TAP_NAME)) else {
                    continue;
                };
                if source.connect_with_audio_node(&node).is_err() {
                    continue;
                }
                // Its output is silence; connected so the browser keeps running it.
                let _ = node.connect_with_audio_node(&tap.ctx.destination());
                let who = pubkey.clone();
                let on_block = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |ev: web_sys::MessageEvent| self.on_block(&who, ev.data()));
                if let Ok(port) = node.port() {
                    port.set_onmessage(Some(on_block.as_ref().unchecked_ref()));
                }
                tap.members.insert(
                    pubkey,
                    Heard {
                        stream_id: stream.id(),
                        source,
                        node,
                        resampler: Resampler::new(tap.ctx.sample_rate() as u32, RATE),
                        segmenter: Segmenter::default(),
                        _on_block: on_block,
                    },
                );
            }
        });
        for (pubkey, speech) in ended {
            self.enqueue(speech, JobKind::Live { pubkey });
        }
    }

    /// A block of one member's audio from the audio thread.
    fn on_block(self, pubkey: &str, data: JsValue) {
        let Ok(block) = data.dyn_into::<js_sys::Float32Array>() else {
            return;
        };
        let mut done = Vec::new();
        self.tap.update_value(|tap| {
            if let Some(heard) = tap.as_mut().and_then(|tap| tap.members.get_mut(pubkey)) {
                let mut resampled = Vec::new();
                heard.resampler.push(&block.to_vec(), &mut resampled);
                done = heard.segmenter.push(&resampled);
            }
        });
        for speech in done {
            self.enqueue(speech, JobKind::Live { pubkey: pubkey.to_string() });
        }
    }

    // ---- The room -------------------------------------------------------------------

    /// Nothing of the room stays: captions on screen, transcripts, speech still waiting.
    /// The model itself holds nothing of any room and stays loaded.
    pub fn clear_room(self) {
        self.lines.set(Vec::new());
        self.transcripts.set(HashMap::new());
        self.link.update_value(|link| {
            if let Some(link) = link {
                link.queue.clear();
            }
        });
    }
}

fn release(heard: Heard) {
    if let Ok(port) = heard.node.port() {
        port.set_onmessage(None);
        // Any message makes the tap post what it holds and stop.
        let _ = port.post_message(&JsValue::NULL);
    }
    let _ = heard.source.disconnect();
    let _ = heard.node.disconnect();
}

/// Whether this site serves the model: a HEAD request for a fixed address, nothing of the
/// room in it. A missing file, or a host that answers every path with its page, is a no.
async fn host_offers_model() -> bool {
    let Some(win) = window() else {
        return false;
    };
    let init = web_sys::RequestInit::new();
    init.set_method("HEAD");
    let Ok(response) = JsFuture::from(win.fetch_with_str_and_init(HOST_MODEL_URL, &init)).await else {
        return false;
    };
    let Ok(response) = response.dyn_into::<web_sys::Response>() else {
        return false;
    };
    let kind = response.headers().get("content-type").ok().flatten().unwrap_or_default();
    response.ok() && !kind.starts_with("text/")
}

async fn fetch_bytes(url: &str) -> Result<js_sys::Uint8Array, String> {
    let win = window().ok_or("no window")?;
    let response: web_sys::Response = JsFuture::from(win.fetch_with_str(url)).await.map_err(error_text)?.dyn_into().map_err(|_| "no response")?;
    if !response.ok() {
        return Err(format!("HTTP {}", response.status()));
    }
    let buffer = JsFuture::from(response.array_buffer().map_err(error_text)?).await.map_err(error_text)?;
    Ok(js_sys::Uint8Array::new(&buffer))
}

/// A recording held in this tab, decoded to what the model takes: mono, 16 kHz.
async fn decode_speech(url: &str) -> Result<Vec<f32>, String> {
    let bytes = fetch_bytes(url).await?;
    // Decoding converts to the context's rate; where a browser refuses 16 kHz, convert here.
    let (ctx, rate) = match web_sys::OfflineAudioContext::new_with_number_of_channels_and_length_and_sample_rate(1, 1, RATE as f32) {
        Ok(ctx) => (ctx, RATE),
        Err(_) => (
            web_sys::OfflineAudioContext::new_with_number_of_channels_and_length_and_sample_rate(1, 1, 48_000.0).map_err(error_text)?,
            48_000,
        ),
    };
    let decoded = JsFuture::from(ctx.decode_audio_data(&bytes.buffer()).map_err(error_text)?).await.map_err(error_text)?;
    let audio: web_sys::AudioBuffer = decoded.dyn_into().map_err(|_| "not audio")?;
    let channels = audio.number_of_channels();
    let mut mono = audio.get_channel_data(0).map_err(error_text)?;
    for channel in 1..channels {
        if let Ok(other) = audio.get_channel_data(channel) {
            for (m, o) in mono.iter_mut().zip(other) {
                *m += o;
            }
        }
    }
    if channels > 1 {
        for sample in &mut mono {
            *sample /= channels as f32;
        }
    }
    if rate == RATE {
        return Ok(mono);
    }
    let mut out = Vec::with_capacity(mono.len() / 3 + 16);
    let mut resampler = Resampler::new(rate, RATE);
    resampler.push(&mono, &mut out);
    resampler.finish(&mut out);
    Ok(out)
}

// ---- Views ------------------------------------------------------------------------------

/// The captions over the room: the last few lines, each with who said it.
pub fn bar(captions: Captions, members: ReadSignal<Vec<MemberUi>>) -> impl IntoView {
    move || {
        captions.live.get().then(|| {
            view! {
                <div class="captions-bar" aria-live="polite">
                    <For each=move || captions.lines.get() key=|line| line.key let:line>
                        {
                            let pubkey = line.pubkey.clone();
                            let name = move || members.with(|m| m.iter().find(|m| m.pubkey == pubkey).map(|m| m.name.clone())).unwrap_or_default();
                            view! {
                                <div class="caption-line" dir="auto">
                                    <span class="caption-name">{name}</span>
                                    <span class="caption-text">{line.text.clone()}</span>
                                </div>
                            }
                        }
                    </For>
                </div>
            }
        })
    }
}

/// The dialog: what captions are, where the model comes from, the language spoken.
pub fn dialog(captions: Captions, lang: ReadSignal<Language>) -> impl IntoView {
    let close = move || {
        captions.dialog.set(false);
        captions.want_live.set(false);
    };
    let pick = move |ev: web_sys::Event| {
        let input: web_sys::HtmlInputElement = event_target(&ev);
        if let Some(file) = input.files().and_then(|files| files.get(0)) {
            captions.load_from_file(file);
        }
        input.set_value("");
    };
    let status = move || match captions.model.get() {
        ModelState::None => t(lang.get(), "captions_model_none").to_string(),
        ModelState::Loading => t(lang.get(), "captions_model_loading").to_string(),
        ModelState::Ready => t(lang.get(), "captions_model_ready").to_string(),
        ModelState::Failed(reason) => t(lang.get(), "captions_model_failed").replace("{reason}", &reason),
    };
    view! {
        <div class="modal-backdrop" on:click=move |_| close()>
            <div class="modal-content captions-modal" on:click=|ev| ev.stop_propagation()>
                <div class="modal-title-row">
                    <h3>{move || t(lang.get(), "captions_title")}</h3>
                    <button id="captions-close-btn" class="btn btn-secondary" on:click=move |_| close()>"✕"</button>
                </div>
                <p class="relays-desc">{move || t(lang.get(), "captions_desc")}</p>
                <p class="captions-status" data-state=move || match captions.model.get() {
                    ModelState::None => "none",
                    ModelState::Loading => "loading",
                    ModelState::Ready => "ready",
                    ModelState::Failed(_) => "failed",
                }>{status}</p>
                {move || (captions.model.get() != ModelState::Ready).then(|| view! {
                    <div class="captions-sources">
                        {move || (captions.host_model.get() == Some(true)).then(|| view! {
                            <button id="captions-host-btn" class="btn btn-primary"
                                disabled=move || captions.model.get() == ModelState::Loading
                                on:click=move |_| captions.load_from_host()>
                                {move || t(lang.get(), "captions_load_host")}
                            </button>
                        })}
                        <label class="btn btn-secondary captions-file-label" class:disabled=move || captions.model.get() == ModelState::Loading>
                            {move || t(lang.get(), "captions_load_file")}
                            <input id="captions-file-input" type="file" accept=".gguf" style="display: none;"
                                disabled=move || captions.model.get() == ModelState::Loading
                                on:change=pick />
                        </label>
                        <p class="captions-hint">{move || t(lang.get(), "captions_file_hint")}</p>
                    </div>
                })}
                <label class="captions-language-row">
                    <span>{move || t(lang.get(), "captions_language")}</span>
                    <select id="captions-language" autocomplete="off"
                        on:change=move |ev| captions.language.set(event_target_value(&ev))
                        prop:value=move || captions.language.get()>
                        {LANGUAGE_CHOICES.iter().map(|(code, label)| {
                            let label = *label;
                            view! {
                                <option value=*code>
                                    {move || if label.is_empty() { t(lang.get(), "captions_language_auto").to_string() } else { label.to_string() }}
                                </option>
                            }
                        }).collect_view()}
                    </select>
                </label>
                {move || (captions.model.get() == ModelState::Ready).then(|| view! {
                    <div class="captions-sources">
                        <button id="captions-live-btn" class="btn btn-primary" on:click=move |_| {
                            if !captions.live.get_untracked() {
                                captions.toggle_live();
                            } else {
                                captions.stop_live();
                            }
                        }>
                            {move || t(lang.get(), if captions.live.get() { "captions_turn_off" } else { "captions_turn_on" })}
                        </button>
                        <button id="captions-unload-btn" class="btn btn-secondary" on:click=move |_| captions.unload()>
                            {move || t(lang.get(), "captions_unload")}
                        </button>
                    </div>
                })}
                <p class="captions-hint">{move || t(lang.get(), "captions_limits")}</p>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f32, level: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize).map(|i| level * (i as f32 * 0.2).sin()).collect()
    }

    #[test]
    fn speech_is_cut_at_pauses() {
        let mut seg = Segmenter::default();
        assert!(seg.push(&tone(1.0, 0.0)).is_empty());
        // Two seconds of speech, then a pause: one stretch, with a little of what came before.
        assert!(seg.push(&tone(2.0, 0.2)).is_empty());
        let done = seg.push(&tone(1.0, 0.0));
        assert_eq!(done.len(), 1);
        let length = done[0].len() as f32 / RATE as f32;
        assert!((3.1..=3.3).contains(&length), "{length}");
        // Nothing more until someone speaks again, whatever the block sizes.
        assert!(seg.push(&tone(3.0, 0.0)).is_empty());
        let mut again = Vec::new();
        for block in tone(1.5, 0.2).chunks(123).chain(tone(1.0, 0.0).chunks(77)) {
            again.extend(seg.push(block));
        }
        assert_eq!(again.len(), 1);
    }

    #[test]
    fn clicks_are_dropped_and_long_speech_is_cut() {
        let mut seg = Segmenter::default();
        assert!(seg.push(&tone(0.1, 0.3)).is_empty());
        assert!(seg.push(&tone(1.0, 0.0)).is_empty());
        // Speech without a pause is cut at the cap.
        let done = seg.push(&tone(30.0, 0.2));
        assert_eq!(done.len(), 2);
        assert!(done.iter().all(|s| s.len() <= MAX_FRAMES * FRAME + PRE_ROLL_FRAMES * FRAME));
        // After six seconds a short pause is enough.
        let mut seg = Segmenter::default();
        seg.push(&tone(7.0, 0.2));
        assert_eq!(seg.push(&tone(0.3, 0.0)).len(), 1);
        // Before that, the same pause is part of the sentence.
        let mut seg = Segmenter::default();
        seg.push(&tone(2.0, 0.2));
        assert!(seg.push(&tone(0.3, 0.0)).is_empty());
        assert!(seg.end().is_some());
        assert!(seg.end().is_none());
    }

    #[test]
    fn long_recordings_are_cut_where_it_is_quiet() {
        assert!(split_windows(&[]).is_empty());
        assert_eq!(split_windows(&tone(10.0, 0.2)), vec![0..10 * RATE as usize]);
        // 70 s with a quiet second at 27 s: the first cut lands in it.
        let mut long = tone(27.0, 0.2);
        long.extend(tone(1.0, 0.0));
        long.extend(tone(42.0, 0.2));
        let windows = split_windows(&long);
        assert_eq!(windows.len(), 3);
        assert!((27 * RATE as usize..28 * RATE as usize).contains(&windows[0].end), "{:?}", windows[0]);
        assert_eq!(windows[0].start, 0);
        assert_eq!(windows[1].start, windows[0].end);
        assert_eq!(windows[2].end, long.len());
        assert!(windows.iter().all(|w| w.len() <= WINDOW_SAMPLES));
    }

    #[test]
    fn sound_descriptions_are_not_captions() {
        assert_eq!(clean_caption("  Hello   there. "), Some("Hello there.".into()));
        assert_eq!(clean_caption("[BLANK_AUDIO]"), None);
        assert_eq!(clean_caption("(music)"), None);
        assert_eq!(clean_caption(" ♪ ♪ "), None);
        assert_eq!(clean_caption("..."), None);
        assert_eq!(clean_caption(""), None);
        assert_eq!(clean_caption("Yes [laughter] of course"), Some("Yes of course".into()));
        assert_eq!(clean_caption("你好"), Some("你好".into()));
    }
}
