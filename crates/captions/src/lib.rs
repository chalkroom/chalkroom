//! Local captions: Whisper speech-to-text, run where the listener is. The page hands 16 kHz
//! mono samples to a Web Worker built from this crate (`worker.rs`); the text comes back to
//! the page and goes nowhere else. Nothing here touches the network or any storage.
//!
//! The model's weights (a quantized Whisper "tiny" in GGUF, tens of megabytes) are given by
//! the page; the tokenizer, configuration and mel filters are small and built in.

mod mel;

use anyhow::{anyhow, bail, Result};
use candle_core::{Device, IndexOp, Tensor};
use candle_nn::ops::softmax;
use candle_transformers::models::whisper::{self as m, quantized_model::Whisper, Config};
use tokenizers::Tokenizer;

/// What the engine is fed: mono samples at this rate.
pub const SAMPLE_RATE: usize = m::SAMPLE_RATE;
/// The longest stretch transcribed in one pass (Whisper's window).
pub const MAX_SECONDS: usize = m::CHUNK_LENGTH;
/// Shorter than this is not worth a pass (a click, a breath).
pub const MIN_SAMPLES: usize = SAMPLE_RATE / 5;
/// Silence kept after the speech, so the model hears the sentence end.
const TAIL_FRAMES: usize = 100;
/// The model was trained on 30 s windows; shorter ones are cheaper but need some room.
const MIN_FRAMES: usize = 500;
/// The longest answer for one window, in tokens, and for each second of sound: nobody
/// speaks faster, so more than that is the model making things up.
const MAX_TOKENS: usize = 200;
const TOKENS_PER_SECOND: usize = 6;
const TOKENS_SPARE: usize = 12;
/// A window the model itself calls silent, and isn't sure about, is dropped.
const NO_SPEECH_THRESHOLD: f32 = 0.6;
const LOGPROB_THRESHOLD: f32 = -1.0;
/// A phrase of up to this many tokens said over and over is the model looping, not someone
/// speaking: short phrases four times in a row, longer ones three times.
const MAX_LOOP_PERIOD: usize = 12;

/// Where `tokens` should end if its tail is a loop: after the phrase's first time.
fn loop_cut(tokens: &[u32]) -> Option<usize> {
    let len = tokens.len();
    (1..=MAX_LOOP_PERIOD).find_map(|period| {
        let times = if period <= 2 { 4 } else { 3 };
        if len < period * times {
            return None;
        }
        let phrase = &tokens[len - period..];
        (2..=times).all(|n| &tokens[len - n * period..len - (n - 1) * period] == phrase).then_some(len - (times - 1) * period)
    })
}

const TOKENIZER: &[u8] = include_bytes!("../assets/tokenizer-tiny.json");
pub(crate) const CONFIG: &[u8] = include_bytes!("../assets/config-tiny.json");
const MEL_FILTERS: &[u8] = include_bytes!("../assets/melfilters.bytes");
pub(crate) fn mel_filters() -> Vec<f32> {
    MEL_FILTERS.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

/// Every GGUF file starts with these bytes.
pub const GGUF_MAGIC: &[u8; 4] = b"GGUF";

/// The languages Whisper's multilingual models know, by their codes.
pub const LANGUAGES: [&str; 99] = [
    "en", "zh", "de", "es", "ru", "ko", "fr", "ja", "pt", "tr", "pl", "ca", "nl", "ar", "sv", "it", "id", "hi", "fi", "vi",
    "he", "uk", "el", "ms", "cs", "ro", "da", "hu", "ta", "no", "th", "ur", "hr", "bg", "lt", "la", "mi", "ml", "cy", "sk",
    "te", "fa", "lv", "bn", "sr", "az", "sl", "kn", "et", "mk", "br", "eu", "is", "hy", "ne", "mn", "bs", "kk", "sq", "sw",
    "gl", "mr", "pa", "si", "km", "sn", "yo", "so", "af", "oc", "ka", "be", "tg", "sd", "gu", "am", "yi", "lo", "uz", "fo",
    "ht", "ps", "tk", "nn", "mt", "sa", "lb", "my", "bo", "tl", "mg", "as", "tt", "haw", "ln", "ha", "ba", "jw", "su",
];

/// What one pass heard.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    /// Empty when the window held no speech.
    pub text: String,
    /// The language spoken, as the model judged or was told.
    pub language: String,
}

pub struct Engine {
    model: Whisper,
    tokenizer: Tokenizer,
    mel_filters: Vec<f32>,
    suppress: Tensor,
    sot: u32,
    transcribe: u32,
    no_timestamps: u32,
    eot: u32,
    no_speech: u32,
    /// Language tokens, in `LANGUAGES` order.
    language_tokens: Vec<u32>,
}

impl Engine {
    /// Build the engine from a quantized Whisper tiny (multilingual) in GGUF.
    pub fn load(weights: &[u8]) -> Result<Self> {
        if weights.len() < 1024 || &weights[..4] != GGUF_MAGIC {
            bail!("not a GGUF model file");
        }
        let device = Device::Cpu;
        let config: Config = serde_json::from_slice(CONFIG)?;
        let tokenizer = Tokenizer::from_bytes(TOKENIZER).map_err(|e| anyhow!("tokenizer: {e}"))?;
        let mel_filters = mel_filters();
        let vb = candle_transformers::quantized_var_builder::VarBuilder::from_gguf_buffer(weights, &device)?;
        let model = Whisper::load(&vb, config.clone()).map_err(|e| anyhow!("not a Whisper tiny model: {e}"))?;
        let token = |text: &str| tokenizer.token_to_id(text).ok_or_else(|| anyhow!("token {text} missing"));
        let suppress: Vec<f32> = (0..config.vocab_size as u32)
            .map(|i| if config.suppress_tokens.contains(&i) { f32::NEG_INFINITY } else { 0.0 })
            .collect();
        let no_speech = m::NO_SPEECH_TOKENS
            .iter()
            .find_map(|text| tokenizer.token_to_id(text))
            .ok_or_else(|| anyhow!("no-speech token missing"))?;
        let language_tokens = LANGUAGES.iter().map(|code| token(&format!("<|{code}|>"))).collect::<Result<Vec<_>>>()?;
        Ok(Self {
            suppress: Tensor::new(suppress.as_slice(), &device)?,
            sot: token(m::SOT_TOKEN)?,
            transcribe: token(m::TRANSCRIBE_TOKEN)?,
            no_timestamps: token(m::NO_TIMESTAMPS_TOKEN)?,
            eot: token(m::EOT_TOKEN)?,
            no_speech,
            language_tokens,
            model,
            tokenizer,
            mel_filters,
        })
    }

    /// Transcribe mono 16 kHz `samples` (in its own language, never translated). `language` is
    /// one of `LANGUAGES`; `None` lets the model judge it from each window. Longer than
    /// `MAX_SECONDS` is taken window by window.
    pub fn transcribe(&mut self, samples: &[f32], language: Option<&str>) -> Result<Heard> {
        let language = match language {
            Some(code) => Some(LANGUAGES.iter().position(|l| *l == code).ok_or_else(|| anyhow!("unknown language {code}"))?),
            None => None,
        };
        let mut text = String::new();
        let mut spoken = None;
        for window in samples.chunks(m::N_SAMPLES) {
            if window.len() < MIN_SAMPLES {
                continue;
            }
            let (piece, used) = self.window(window, language)?;
            let piece = piece.trim();
            if !piece.is_empty() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(piece);
                spoken.get_or_insert(used);
            }
        }
        let language = spoken.or(language).map(|i| LANGUAGES[i]).unwrap_or("").to_string();
        Ok(Heard { text, language })
    }

    /// One window of at most 30 s: its text ("" for silence) and the language used.
    fn window(&mut self, samples: &[f32], language: Option<usize>) -> Result<(String, usize)> {
        let device = Device::Cpu;
        let config = self.model.config.clone();
        // Only what holds sound, plus a little silence: the encoder's cost follows the length.
        let content = samples.len() / m::HOP_LENGTH;
        let frames = (content + TAIL_FRAMES).clamp(MIN_FRAMES, m::N_FRAMES);
        let mel = mel::log_mel(samples, &self.mel_filters, config.num_mel_bins, frames);
        let mel = Tensor::from_vec(mel, (1, config.num_mel_bins, frames), &device)?;
        let features = self.model.encoder.forward(&mel, true)?;

        let language = match language {
            Some(index) => index,
            None => self.detect_language(&features)?,
        };
        let mut tokens = vec![self.sot, self.language_tokens[language], self.transcribe, self.no_timestamps];
        let prompt = tokens.len();
        let mut sum_logprob = 0f32;
        let mut no_speech_prob = 0f32;
        let seconds = samples.len().div_ceil(SAMPLE_RATE);
        let max_tokens = (seconds * TOKENS_PER_SECOND + TOKENS_SPARE).min(MAX_TOKENS);
        for step in 0..max_tokens {
            let input = Tensor::new(tokens.as_slice(), &device)?.unsqueeze(0)?;
            let ys = self.model.decoder.forward(&input, &features, step == 0)?;
            if step == 0 {
                let logits = self.model.decoder.final_linear(&ys.i(..1)?)?.i(0)?.i(0)?;
                no_speech_prob = softmax(&logits, 0)?.i(self.no_speech as usize)?.to_scalar::<f32>()?;
            }
            let (_, seq_len, _) = ys.dims3()?;
            let logits = self.model.decoder.final_linear(&ys.i((..1, seq_len - 1..))?)?.i(0)?.i(0)?;
            let logits = logits.broadcast_add(&self.suppress)?;
            let probs: Vec<f32> = softmax(&logits, 0)?.to_vec1()?;
            let (next, prob) = probs
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.total_cmp(b))
                .map(|(i, p)| (i as u32, *p))
                .ok_or_else(|| anyhow!("empty vocabulary"))?;
            if next == self.eot {
                break;
            }
            tokens.push(next);
            sum_logprob += prob.max(f32::MIN_POSITIVE).ln();
            if let Some(cut) = loop_cut(&tokens[prompt..]) {
                tokens.truncate(prompt + cut);
                break;
            }
        }
        self.model.reset_kv_cache();
        let said = &tokens[prompt..];
        let avg_logprob = sum_logprob / (said.len() as f32 + 1.0);
        if said.is_empty() || (no_speech_prob > NO_SPEECH_THRESHOLD && avg_logprob < LOGPROB_THRESHOLD) {
            return Ok((String::new(), language));
        }
        let text = self.tokenizer.decode(said, true).map_err(|e| anyhow!("decode: {e}"))?;
        Ok((text, language))
    }

    /// The language the model finds most likely for these audio features.
    fn detect_language(&mut self, features: &Tensor) -> Result<usize> {
        let input = Tensor::new(&[[self.sot]], &Device::Cpu)?;
        let ys = self.model.decoder.forward(&input, features, true)?;
        let logits: Vec<f32> = self.model.decoder.final_linear(&ys.i(..1)?)?.i(0)?.i(0)?.to_vec1()?;
        self.model.reset_kv_cache();
        self.language_tokens
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| logits[**a as usize].total_cmp(&logits[**b as usize]))
            .map(|(i, _)| i)
            .ok_or_else(|| anyhow!("no languages"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_is_not_a_model_is_refused() {
        assert!(Engine::load(b"").is_err());
        assert!(Engine::load(&[0u8; 4096]).is_err());
        assert!(Engine::load(b"<!DOCTYPE html><html>").is_err());
        // The right magic, nothing behind it.
        let mut fake = b"GGUF".to_vec();
        fake.extend([0u8; 4096]);
        assert!(Engine::load(&fake).is_err());
    }

    #[test]
    fn a_phrase_said_over_and_over_is_cut_after_its_first_time() {
        assert_eq!(loop_cut(&[]), None);
        assert_eq!(loop_cut(&[1, 2, 3, 4, 5, 6]), None);
        // One token: four in a row.
        assert_eq!(loop_cut(&[9, 7, 7, 7]), None);
        assert_eq!(loop_cut(&[9, 7, 7, 7, 7]), Some(2));
        // A phrase of three: three times.
        assert_eq!(loop_cut(&[1, 2, 3, 1, 2, 3]), None);
        assert_eq!(loop_cut(&[8, 1, 2, 3, 1, 2, 3, 1, 2, 3]), Some(4));
        // Something said twice is speech.
        assert_eq!(loop_cut(&[1, 2, 3, 4, 5, 1, 2, 3, 4, 5]), None);
        // A longer phrase than we look for is left alone.
        let long: Vec<u32> = (0..3).flat_map(|_| 0..=MAX_LOOP_PERIOD as u32).collect();
        assert_eq!(loop_cut(&long), None);
    }

    #[test]
    fn the_built_in_parts_fit_the_model() {
        let config: Config = serde_json::from_slice(CONFIG).unwrap();
        assert_eq!(config.num_mel_bins, 80);
        assert_eq!(MEL_FILTERS.len(), 80 * (m::N_FFT / 2 + 1) * 4);
        let tokenizer = Tokenizer::from_bytes(TOKENIZER).unwrap();
        for code in LANGUAGES {
            assert!(tokenizer.token_to_id(&format!("<|{code}|>")).is_some(), "{code}");
        }
        assert!(tokenizer.token_to_id(m::SOT_TOKEN).is_some());
    }

    /// The whole path on real speech, where the model is at hand (`make captions-model`); it
    /// passes, saying so, elsewhere.
    #[test]
    fn speech_becomes_its_text() {
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let wav = std::fs::read(here.join("tests/data/speech.wav")).unwrap();
        let Ok(weights) = std::fs::read(here.join("../client/models/whisper-tiny.gguf")) else {
            eprintln!("no model in crates/client/models (make captions-model): speech test not run");
            return;
        };
        // 16-bit mono 16 kHz PCM: everything after the "data" chunk's header.
        let data = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let samples: Vec<f32> = wav[data..].chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0).collect();
        let mut engine = Engine::load(&weights).unwrap();
        let heard = engine.transcribe(&samples, None).unwrap();
        assert_eq!(heard.language, "en");
        let text = heard.text.to_lowercase();
        assert!(text.contains("ask not what your country can do for you"), "{text}");
        // Told the language, the same words; silence gives nothing.
        let told = engine.transcribe(&samples[..SAMPLE_RATE * 4], Some("en")).unwrap();
        assert!(told.text.to_lowercase().contains("fellow americans"), "{}", told.text);
        assert_eq!(engine.transcribe(&vec![0.0; SAMPLE_RATE * 3], Some("en")).unwrap().text, "");
        assert!(engine.transcribe(&samples, Some("xx")).is_err());
    }
}
