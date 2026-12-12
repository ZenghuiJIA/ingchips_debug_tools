use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaveformStats {
    pub count: usize,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
    pub rms: f64,
    pub peak_to_peak: f64,
    pub std_dev: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FftResult {
    pub peak_frequency_hz: f64,
    pub peak_magnitude: f64,
    pub sample_rate_hz: f64,
    pub bins: Vec<(f64, f64)>,
}

pub fn measure_waveform(samples: &[f64]) -> Option<WaveformStats> {
    let mut count = 0usize;
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut sum = 0.0;
    let mut sq_sum = 0.0;
    for &v in samples {
        if !v.is_finite() {
            continue;
        }
        count += 1;
        if v < min {
            min = v;
        }
        if v > max {
            max = v;
        }
        sum += v;
        sq_sum += v * v;
    }
    if count == 0 {
        return None;
    }
    let n = count as f64;
    let mean = sum / n;
    let rms = (sq_sum / n).sqrt();
    let variance = samples
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| (v - mean).powi(2))
        .sum::<f64>()
        / n;
    Some(WaveformStats {
        count,
        min,
        max,
        mean,
        rms,
        peak_to_peak: max - min,
        std_dev: variance.sqrt(),
    })
}

pub fn compute_fft(samples: &[f64], sample_rate_hz: f64) -> Option<FftResult> {
    if !sample_rate_hz.is_finite() || sample_rate_hz <= 0.0 {
        return None;
    }
    // Use the most recent finite samples (up to 1024 points) so FFT reflects the latest signal.
    let finite: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.len() < 4 {
        return None;
    }
    let take_len = finite.len().min(1024);
    let slice = &finite[finite.len() - take_len..];
    let n = take_len.next_power_of_two();
    let mut re = vec![0.0_f64; n];
    let mut im = vec![0.0_f64; n];
    let mean = slice.iter().sum::<f64>() / (take_len as f64);
    // Apply Hann window strictly over `take_len` (zero-padded to `n`), avoiding edge step discontinuity.
    let denom = (take_len as f64 - 1.0).max(1.0);
    let mut win_sum = 0.0_f64;
    for (i, &s) in slice.iter().enumerate() {
        let w = 0.5 * (1.0 - (2.0 * PI * i as f64 / denom).cos());
        re[i] = (s - mean) * w;
        win_sum += w;
    }
    if win_sum <= 1e-12 {
        return None;
    }

    // In-place Cooley-Tukey Radix-2 FFT — O(N log N)
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let mut len = 2usize;
    while len <= n {
        let half_len = len >> 1;
        let ang = -2.0 * PI / (len as f64);
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0_f64;
            let mut w_im = 0.0_f64;
            for k in 0..half_len {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half_len] * w_re - im[i + k + half_len] * w_im;
                let v_im = re[i + k + half_len] * w_im + im[i + k + half_len] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half_len] = u_re - v_re;
                im[i + k + half_len] = u_im - v_im;
                let next_w_re = w_re * wlen_re - w_im * wlen_im;
                let next_w_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_w_re;
                w_im = next_w_im;
            }
            i += len;
        }
        len <<= 1;
    }

    let half = n / 2;
    let mut bins = Vec::with_capacity(half);
    let mut peak_freq = 0.0;
    let mut peak_mag = 0.0;
    // Coherent gain correction for one-sided Hann-windowed spectrum: 2.0 / sum(window).
    let scale = 2.0 / win_sum;
    for k in 1..half {
        let mag = (re[k] * re[k] + im[k] * im[k]).sqrt() * scale;
        let freq = (k as f64) * sample_rate_hz / (n as f64);
        if mag > peak_mag {
            peak_mag = mag;
            peak_freq = freq;
        }
        bins.push((freq, mag));
    }

    Some(FftResult {
        peak_frequency_hz: peak_freq,
        peak_magnitude: peak_mag,
        sample_rate_hz,
        bins,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_sine_wave_and_detects_fft_peak_with_accurate_amplitude() {
        let sr = 128.0;
        let freq = 8.0;
        let samples: Vec<f64> = (0..128)
            .map(|i| (2.0 * PI * freq * i as f64 / sr).sin())
            .collect();
        let stats = measure_waveform(&samples).unwrap();
        assert!((stats.peak_to_peak - 2.0).abs() < 0.01);
        let fft = compute_fft(&samples, sr).unwrap();
        assert!((fft.peak_frequency_hz - freq).abs() < 1.5);
        // Coherent gain corrected peak magnitude of unit-amplitude sine should be ~1.0
        assert!((fft.peak_magnitude - 1.0).abs() < 0.12, "got {}", fft.peak_magnitude);
    }

    #[test]
    fn filters_non_finite_samples_and_handles_non_pow2_hann_window() {
        let sr = 300.0;
        let freq = 25.0;
        let mut samples: Vec<f64> = (0..300)
            .map(|i| 2.0 * (2.0 * PI * freq * i as f64 / sr).sin())
            .collect();
        samples.push(f64::NAN);
        samples.push(f64::INFINITY);
        let stats = measure_waveform(&samples).unwrap();
        assert_eq!(stats.count, 300);
        assert!(stats.peak_to_peak.is_finite());
        let fft = compute_fft(&samples, sr).unwrap();
        assert!((fft.peak_frequency_hz - freq).abs() < 1.5);
        assert!((fft.peak_magnitude - 2.0).abs() < 0.25, "got {}", fft.peak_magnitude);
        assert!(compute_fft(&samples, f64::INFINITY).is_none());
    }
}
