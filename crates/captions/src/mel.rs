//! Whisper's log-mel spectrogram on one thread (a Web Worker has no others to spawn), for
//! just the frames asked for. Same numbers as the model library's own (which follows
//! whisper.cpp); a test holds the two together.

use candle_transformers::models::whisper::{HOP_LENGTH, N_FFT};

/// Bins of one frame's spectrum.
const N_BINS: usize = N_FFT / 2 + 1;

/// Interleaved (re, im) spectrum of `input`: radix-2 where the length is even, a plain
/// transform where it is odd (400 = 16 × 25).
fn fft(input: &[f32]) -> Vec<f32> {
    let n = input.len();
    if n == 1 {
        return vec![input[0], 0.0];
    }
    if n % 2 == 1 {
        let mut out = Vec::with_capacity(2 * n);
        for k in 0..n {
            let (mut re, mut im) = (0f32, 0f32);
            for (j, sample) in input.iter().enumerate() {
                let angle = std::f32::consts::TAU * k as f32 * j as f32 / n as f32;
                re += sample * angle.cos();
                im -= sample * angle.sin();
            }
            out.push(re);
            out.push(im);
        }
        return out;
    }
    let even: Vec<f32> = input.iter().step_by(2).copied().collect();
    let odd: Vec<f32> = input.iter().skip(1).step_by(2).copied().collect();
    let (even, odd) = (fft(&even), fft(&odd));
    let mut out = vec![0f32; 2 * n];
    for k in 0..n / 2 {
        let theta = std::f32::consts::TAU * k as f32 / n as f32;
        let (re, im) = (theta.cos(), -theta.sin());
        let (re_odd, im_odd) = (odd[2 * k], odd[2 * k + 1]);
        out[2 * k] = even[2 * k] + re * re_odd - im * im_odd;
        out[2 * k + 1] = even[2 * k + 1] + re * im_odd + im * re_odd;
        out[2 * (k + n / 2)] = even[2 * k] - re * re_odd + im * im_odd;
        out[2 * (k + n / 2) + 1] = even[2 * k + 1] - re * im_odd - im * re_odd;
    }
    out
}

/// The first `frames` frames (10 ms each) of `samples`' log-mel spectrogram, silence where
/// the samples end: `n_mels` rows of `frames` values, row after row. `filters` holds
/// `n_mels` rows of `N_FFT / 2 + 1` weights.
pub fn log_mel(samples: &[f32], filters: &[f32], n_mels: usize, frames: usize) -> Vec<f32> {
    let hann: Vec<f32> = (0..N_FFT).map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / N_FFT as f32).cos())).collect();
    let mut mel = vec![0f32; n_mels * frames];
    let mut frame = vec![0f32; N_FFT];
    for i in 0..frames {
        let offset = i * HOP_LENGTH;
        for (j, value) in frame.iter_mut().enumerate() {
            *value = samples.get(offset + j).map_or(0.0, |s| hann[j] * s);
        }
        let spectrum = fft(&frame);
        let mut power: Vec<f32> = (0..N_FFT).map(|j| spectrum[2 * j] * spectrum[2 * j] + spectrum[2 * j + 1] * spectrum[2 * j + 1]).collect();
        for j in 1..N_FFT / 2 {
            power[j] += power[N_FFT - j];
        }
        for (j, row) in filters.chunks_exact(N_BINS).take(n_mels).enumerate() {
            let sum: f32 = row.iter().zip(&power).map(|(weight, p)| weight * p).sum();
            mel[j * frames + i] = sum.max(1e-10).log10();
        }
    }
    let floor = mel.iter().copied().fold(f32::MIN, f32::max) - 8.0;
    for value in &mut mel {
        *value = value.max(floor) / 4.0 + 1.0;
    }
    mel
}

#[cfg(test)]
mod tests {
    use super::*;
    use candle_transformers::models::whisper::{self as m, Config};

    #[test]
    fn same_numbers_as_the_model_library() {
        let config: Config = serde_json::from_slice(crate::CONFIG).unwrap();
        let filters = crate::mel_filters();
        // Three seconds of something with structure: two tones and a sweep.
        let samples: Vec<f32> = (0..3 * m::SAMPLE_RATE)
            .map(|i| {
                let t = i as f32 / m::SAMPLE_RATE as f32;
                0.3 * (t * 440.0 * std::f32::consts::TAU).sin() + 0.2 * (t * t * 900.0).sin() + 0.05 * (t * 3100.0).cos()
            })
            .collect();
        let theirs = m::audio::pcm_to_mel(&config, &samples, &filters);
        let total = theirs.len() / config.num_mel_bins;
        let frames = 700;
        let ours = log_mel(&samples, &filters, config.num_mel_bins, frames);
        assert_eq!(ours.len(), config.num_mel_bins * frames);
        for j in 0..config.num_mel_bins {
            for i in 0..frames {
                let (a, b) = (ours[j * frames + i], theirs[j * total + i]);
                assert!((a - b).abs() < 1e-3, "mel {j}, frame {i}: {a} vs {b}");
            }
        }
    }
}
