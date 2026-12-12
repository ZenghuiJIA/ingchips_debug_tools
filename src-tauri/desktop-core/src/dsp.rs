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
    if samples.is_empty() {
        return None;
    }
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    let mut sum = 0.0;
    let mut sq_sum = 0.0;
    for &v in samples {
        if v < min {
            min = v;
        }
        if v > max {
            max = v;
        }
        sum += v;
        sq_sum += v * v;
    }
    let n = samples.len() as f64;
    let mean = sum / n;
    let rms = (sq_sum / n).sqrt();
    let variance = samples.iter().map(|&v| (v - mean).powi(2)).sum::<f64>() / n;
    Some(WaveformStats {
        count: samples.len(),
        min,
        max,
        mean,
        rms,
        peak_to_peak: max - min,
        std_dev: variance.sqrt(),
    })
}

pub fn compute_fft(samples: &[f64], sample_rate_hz: f64) -> Option<FftResult> {
    if samples.len() < 4 || sample_rate_hz <= 0.0 {
        return None;
    }
    let n = samples.len().min(256).next_power_of_two();
    let mut re = vec![0.0; n];
    let im = vec![0.0; n];
    let mean = samples.iter().sum::<f64>() / samples.len() as f64;
    for (i, &s) in samples.iter().take(n).enumerate() {
        // Hann window
        let w = 0.5 * (1.0 - (2.0 * PI * i as f64 / (n as f64 - 1.0)).cos());
        re[i] = (s - mean) * w;
    }

    // Simple DFT on first n/2 bins (n <= 256 so this is < 30us)
    let half = n / 2;
    let mut bins = Vec::with_capacity(half);
    let mut peak_freq = 0.0;
    let mut peak_mag = 0.0;
    for k in 1..half {
        let mut r = 0.0;
        let mut im_acc = 0.0;
        for t in 0..n {
            let angle = -2.0 * PI * (k as f64) * (t as f64) / (n as f64);
            r += re[t] * angle.cos() - im[t] * angle.sin();
            im_acc += re[t] * angle.sin() + im[t] * angle.cos();
        }
        let mag = (r * r + im_acc * im_acc).sqrt() * 2.0 / n as f64;
        let freq = k as f64 * sample_rate_hz / n as f64;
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
    fn measures_sine_wave_and_detects_fft_peak() {
        let sr = 128.0;
        let freq = 8.0;
        let samples: Vec<f64> = (0..128)
            .map(|i| (2.0 * PI * freq * i as f64 / sr).sin())
            .collect();
        let stats = measure_waveform(&samples).unwrap();
        assert!((stats.peak_to_peak - 2.0).abs() < 0.01);
        let fft = compute_fft(&samples, sr).unwrap();
        assert!((fft.peak_frequency_hz - freq).abs() < 1.5);
    }
}
