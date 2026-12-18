use rustfft::{num_complex::Complex, FftPlanner};
use nietzschean_can1ne_distortion_wave::oversampling::{latency_samples, Oversampler};
use nietzschean_can1ne_distortion_wave::shaper::{identity, presets, Mode, Tables};

const N: usize = 16384;
const FS_BIN: usize = 2000; // ~5.9 kHz at 48 kHz; odd harmonics 3,5,7.. fold to distinct non-harmonic bins

fn run(stages: usize, tables: &Tables, input: &[f32]) -> Vec<f32> {
    let mut os = Oversampler::new();
    os.set_stages(stages);
    let shape = |x: f32| tables.shape(Mode::Free, x);
    input.iter().map(|&x| os.process(x, &shape)).collect()
}

fn sine(bin: usize, amp: f32, len: usize) -> Vec<f32> {
    (0..len).map(|n| amp * (2.0 * std::f32::consts::PI * bin as f32 * n as f32 / N as f32).sin()).collect()
}

#[test]
fn identity_through_oversampler_is_delayed_passthrough() {
    let t = Tables::new();
    t.rebuild(&identity());
    let input = sine(100, 0.8, 4096); // ~ 290 Hz at 48k... well inside the passband
    for stages in 0..=3 {
        let out = run(stages, &t, &input);
        let lat = latency_samples(stages);
        let err = (lat + 200..input.len()).map(|n| (out[n] - input[n - lat]).abs()).fold(0.0f32, f32::max);
        assert!(err < 2e-3, "stages={stages} max error {err}");
    }
}

/// Energy (power) in all FFT bins that are not legitimate harmonics of the fundamental, relative to
/// the fundamental's power. At bin-exact frequency, anything at a folded harmonic is aliasing.
fn alias_ratio(out: &[f32]) -> f32 {
    let mut buf: Vec<Complex<f32>> = out.iter().map(|&v| Complex::new(v, 0.0)).collect();
    FftPlanner::new().plan_fft_forward(N).process(&mut buf);
    let power = |k: usize| buf[k].norm_sqr();
    let legit = |k: usize| (1..).map(|h| h * FS_BIN).take_while(|&b| b < N / 2 + 2).any(|b| k.abs_diff(b) <= 1);
    let alias: f32 = (1..N / 2).filter(|&k| !legit(k)).map(power).sum();
    alias / power(FS_BIN)
}

#[test]
fn oversampling_reduces_aliasing() {
    let t = Tables::new();
    t.rebuild(&presets::get(2)); // hard clip: rich harmonics
    let warmup = 1024;
    let input = sine(FS_BIN, 0.95, N + warmup);
    let ratios: Vec<f32> = (0..=3).map(|s| alias_ratio(&run(s, &t, &input)[warmup..])).collect();
    let db = |r: f32| 10.0 * r.log10();
    println!("alias/fundamental (dB): 1x {:.1}, 2x {:.1}, 4x {:.1}, 8x {:.1}", db(ratios[0]), db(ratios[1]), db(ratios[2]), db(ratios[3]));
    assert!(ratios[1] < ratios[0] * 0.1, "2x should cut aliasing >10 dB");
    assert!(ratios[2] < ratios[1], "4x better than 2x");
    assert!(ratios[3] < ratios[0] * 0.001, "8x should cut aliasing >30 dB vs 1x");
}
