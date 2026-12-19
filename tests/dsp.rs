use rustfft::{num_complex::Complex, FftPlanner};
use distortion_wave::oversampling::{latency_samples, Oversampler};
use distortion_wave::draw::{Stroke, DEFAULT_SMOOTH};
use distortion_wave::shaper::{dc_offset, identity_table, presets, shape_table, Curve, Mode, Shaper, Tables, TABLE_LEN};
use std::sync::Arc;

fn table_of(points: &[[f32; 2]]) -> Vec<f32> {
    let mut t = vec![0.0; TABLE_LEN];
    Curve::new(points).fill_table(&mut t);
    t
}

const N: usize = 16384;
const FS_BIN: usize = 2000; // ~5.9 kHz at 48 kHz; odd harmonics 3,5,7.. fold to distinct non-harmonic bins

fn run(stages: usize, table: &[f32], input: &[f32]) -> Vec<f32> {
    let mut os = Oversampler::new();
    os.set_stages(stages);
    let shape = |x: f32| shape_table(table, Mode::Free, x);
    input.iter().map(|&x| os.process(x, &shape)).collect()
}

fn sine(bin: usize, amp: f32, len: usize) -> Vec<f32> {
    (0..len).map(|n| amp * (2.0 * std::f32::consts::PI * bin as f32 * n as f32 / N as f32).sin()).collect()
}

#[test]
fn identity_through_oversampler_is_delayed_passthrough() {
    let t = identity_table();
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
    let t = table_of(&presets::get(2)); // hard clip: rich harmonics
    let warmup = 1024;
    let input = sine(FS_BIN, 0.95, N + warmup);
    let ratios: Vec<f32> = (0..=3).map(|s| alias_ratio(&run(s, &t, &input)[warmup..])).collect();
    let db = |r: f32| 10.0 * r.log10();
    println!("alias/fundamental (dB): 1x {:.1}, 2x {:.1}, 4x {:.1}, 8x {:.1}", db(ratios[0]), db(ratios[1]), db(ratios[2]), db(ratios[3]));
    assert!(ratios[1] < ratios[0] * 0.1, "2x should cut aliasing >10 dB");
    assert!(ratios[2] < ratios[1], "4x better than 2x");
    assert!(ratios[3] < ratios[0] * 0.001, "8x should cut aliasing >30 dB vs 1x");
}

/// A freehand stroke as a mouse would deliver it: ~2 px steps across a 420 px editor with a few
/// pixels of hand jitter on y, written with the given live-smoothing amount.
fn drawn_curve(smooth: f32) -> Vec<f32> {
    let mut t = identity_table();
    let mut stroke = Stroke::begin(&t, smooth);
    let mut seed = 0x1234_5678u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as f32 / (1 << 24) as f32 - 0.5
    };
    let steps = 210;
    let mut prev = [-1.0f32, -0.9];
    for i in 1..=steps {
        let x = -1.0 + 2.0 * i as f32 / steps as f32;
        let base = (x * 2.2).tanh() * 0.9;
        let p = [x, (base + rnd() * 0.05).clamp(-1.0, 1.0)]; // +-0.025 = about +-5 px
        stroke.segment(prev, p);
        prev = p;
    }
    stroke.apply(&mut t);
    t
}

fn alias_db(table: &[f32], stages: usize) -> f32 {
    let warmup = 1024;
    let input = sine(FS_BIN, 0.95, N + warmup);
    10.0 * alias_ratio(&run(stages, table, &input)[warmup..]).log10()
}

#[test]
fn smoothing_cuts_aliasing_of_a_jagged_drawn_curve() {
    let raw = drawn_curve(0.0);
    let default = drawn_curve(DEFAULT_SMOOTH);
    let smooth_spline = table_of(&presets::get(1));
    println!("non-harmonic energy / fundamental (dB), freehand stroke, 8x oversampling = stages 3:");
    let mut rows = Vec::new();
    for stages in [2usize, 3] {
        let (r, d, s) = (alias_db(&raw, stages), alias_db(&default, stages), alias_db(&smooth_spline, stages));
        println!("  stages {stages}: raw {r:6.1}  default smooth ({DEFAULT_SMOOTH}) {d:6.1}  (soft-clip preset {s:6.1})");
        rows.push((r, d));
    }
    let (r2, d2) = rows[0];
    let (r8, d8) = rows[1];
    assert!(d2 < r2 - 8.0, "4x: raw {r2:.1} dB, smoothed {d2:.1} dB");
    assert!(d8 < r8 - 20.0, "8x: default smoothing should cut non-harmonic energy by >20 dB: raw {r8:.1} dB, smoothed {d8:.1} dB");
}

/// Hammer the shared table from a writer thread (what a Pencil drag does) while the audio-side
/// `Shaper` refreshes and shapes; every block must see a complete table, never a torn one.
#[test]
fn table_swap_under_continuous_drawing_is_never_torn() {
    let shared = Arc::new(Tables::new());
    shared.publish(&vec![0.0; TABLE_LEN]); // start from a constant table so every state is constant
    let writer = {
        let shared = shared.clone();
        std::thread::spawn(move || {
            // Each published table is a constant level, so a torn read shows as two levels.
            for k in 0..20000u32 {
                let level = ((k % 200) as f32 / 100.0) - 1.0;
                shared.publish(&vec![level; TABLE_LEN]);
            }
        })
    };
    let mut audio = Shaper::new(shared, 64.0);
    let mut updates = 0;
    while !writer.is_finished() {
        updates += audio.refresh() as u32;
        let blend = audio.advance();
        let (lo, hi) = (audio.shape(Mode::Free, blend, -0.9), audio.shape(Mode::Free, blend, 0.9));
        // Both ends of a constant table are equal unless the crossfade of two constants mixes
        // them identically; a torn read would make them differ.
        assert!((lo - hi).abs() < 1e-5, "torn table: {lo} vs {hi}");
    }
    writer.join().unwrap();
    println!("audio side picked up {updates} of 20000 published tables");
    assert!(updates > 0);
}

/// The audio-thread path (`refresh` + `advance` + `shape`) must not allocate. nih_plug's
/// `assert_process_allocs` guards the real plugin in debug builds; this checks the same calls
/// directly under the same allocation guard.
#[test]
fn audio_path_does_not_allocate() {
    // nih_plug (feature assert_process_allocs) installs assert_no_alloc's allocator as the global one;
    // any allocation inside the guarded closure aborts the test process.
    let shared = Arc::new(Tables::new());
    let mut audio = Shaper::new(shared.clone(), 64.0);
    let table = drawn_curve(DEFAULT_SMOOTH);
    let mut acc = 0.0f32;
    assert_no_alloc::assert_no_alloc(|| {
    for block in 0..200 {
        shared.publish(&table); // writer side; allocation-free too
        audio.refresh();
        for n in 0..256 {
            let blend = audio.advance();
            acc += audio.shape(if block % 2 == 0 { Mode::Free } else { Mode::Symmetric }, blend, n as f32 / 128.0 - 1.0);
        }
    }
    });
    assert!(acc.is_finite());
}

#[test]
#[ignore = "tuning aid: cargo test --test dsp sweep -- --ignored --nocapture"]
fn sweep_smoothing_amount() {
    for amt in [0.0f32, 0.1, 0.25, 0.4, 0.5, 0.6, 0.75, 1.0] {
        let t = drawn_curve(amt);
        let wiggle: f32 = t.windows(3).map(|w| (w[0] - 2.0 * w[1] + w[2]).abs()).sum::<f32>() / TABLE_LEN as f32;
        println!("smooth {amt:4.2}: 8x {:6.1} dB, 4x {:6.1} dB, mean |d2| {wiggle:.2e}", alias_db(&t, 3), alias_db(&t, 2));
    }
}

/// Digital silence in must give exactly f(0) out, and f(0) must be 0 for everything the plugin can
/// produce without the user deliberately drawing a non-zero value at x=0. `Stroke`/`Refit` cases
/// exercise the edit paths the owner can reach; each is run through every oversampling factor and
/// both modes (Symmetric subtracts f(0), so it must be silent for every table).
#[test]
fn silence_in_gives_silence_out() {
    use distortion_wave::curve_state::CurveState;
    let centre = |c: &CurveState| c.read(|d| d.table.clone());
    let stroke = |c: &CurveState, smooth: f32, seg: ([f32; 2], [f32; 2])| {
        c.edit_table(|t| {
            let mut s = Stroke::begin(t, smooth);
            s.segment(seg.0, seg.1);
            s.apply(t);
        })
    };
    let mut cases: Vec<(String, Vec<f32>)> = Vec::new();
    let c = CurveState::new();
    cases.push(("fresh".into(), centre(&c)));
    for (i, n) in presets::NAMES.iter().enumerate() {
        c.set_points(&presets::get(i));
        cases.push((format!("preset {n}"), centre(&c)));
        stroke(&c, DEFAULT_SMOOTH, ([0.3, 0.2], [0.8, 0.9]));
        cases.push((format!("{n} + positive-half stroke"), centre(&c)));
        c.refit();
        cases.push((format!("{n} + stroke + Refit"), centre(&c)));
    }
    c.set_points(&presets::get(0));
    stroke(&c, 0.0, ([-0.9, -0.2], [-0.4, -0.8]));
    cases.push(("negative-half stroke".into(), centre(&c)));
    // Pencil strokes must leave f(0) alone unless smoothing reaches it; Symmetric covers any value.
    let mut asym = vec![0.0; TABLE_LEN];
    asym.iter_mut().enumerate().for_each(|(i, v)| *v = identity_table()[i] * 0.5 + 0.07);
    cases.push(("deliberately offset curve".into(), asym));

    for (name, t) in &cases {
        let f0 = t[TABLE_LEN / 2];
        for stages in 0..=3 {
            for mode in [Mode::Free, Mode::Symmetric] {
                let mut os = Oversampler::new();
                os.set_stages(stages);
                let shape = |x: f32| shape_table(t, mode, x);
                // The filters start cleared, so allow them to fill; after that the output is constant.
                let out: Vec<f32> = (0..400).map(|_| os.process(0.0, &shape)).collect();
                let want = if mode == Mode::Free { f0 } else { 0.0 };
                let err = out[200..].iter().map(|v| (v - want).abs()).fold(0.0f32, f32::max);
                assert!(err < 1e-6, "{name} {mode:?} stages {stages}: silence gives error {err} vs f(0)={want}");
            }
        }
        if name != "deliberately offset curve" {
            assert!(f0.abs() < 1e-6, "{name}: f(0) = {f0} but nothing drew there");
        }
    }
}

fn stroked_f0(smooth: f32, seg: ([f32; 2], [f32; 2])) -> (f32, f32, Vec<f32>) {
    use distortion_wave::curve_state::CurveState;
    let c = CurveState::new();
    c.edit_table(|t| {
        let mut s = Stroke::begin(t, smooth);
        s.segment(seg.0, seg.1);
        s.apply(t);
    });
    let t = c.read(|d| d.table.clone());
    (dc_offset(&t, Mode::Free), dc_offset(&t, Mode::Symmetric), t)
}

#[test]
fn dc_offset_reads_f0_from_the_lut() {
    let (free, sym, _) = stroked_f0(0.5, ([0.02, 0.6], [0.5, 0.6]));
    assert!((free - 0.11).abs() < 0.01, "smooth 0.5: {free}");
    assert_eq!(sym, 0.0, "Symmetric measures from the origin");
    let (free, sym, _) = stroked_f0(1.0, ([0.02, 0.6], [0.5, 0.6]));
    assert!((free - 0.18).abs() < 0.01, "smooth 1.0: {free}");
    assert_eq!(sym, 0.0);
    // A plain offset table: Free reports it, Symmetric reports the effective value (zero).
    let t: Vec<f32> = identity_table().iter().map(|v| v * 0.5 + 0.07).collect();
    assert!((dc_offset(&t, Mode::Free) - 0.07).abs() < 1e-6);
    assert_eq!(dc_offset(&t, Mode::Symmetric), 0.0);
}

#[test]
fn stroke_missing_the_smoothing_radius_leaves_f0_exactly_zero() {
    let (free, sym, _) = stroked_f0(0.5, ([0.5, 0.0], [0.9, 0.9]));
    assert_eq!(free, 0.0);
    assert_eq!(sym, 0.0);
    let (free, _, _) = stroked_f0(0.0, ([0.1, 0.5], [0.9, 0.9]));
    assert_eq!(free, 0.0);
}

/// The indicator is display-only: the audio for a fixed input through each preset, both modes,
/// must stay bit-identical to the value recorded before the indicator was added.
/// The hashes were recorded on x86_64. Other architectures may legitimately differ in the last
/// bit (FMA contraction, libm `sin` in the test input), so this guard only runs there.
#[test]
#[cfg(target_arch = "x86_64")]
fn audio_output_is_bit_identical_through_presets() {
    let input: Vec<f32> = (0..4096).map(|n| 0.9 * (n as f32 * 0.037).sin() + 0.3 * (n as f32 * 0.31).sin()).collect();
    let mut sums = Vec::new();
    for i in 0..presets::NAMES.len() {
        let t = table_of(&presets::get(i));
        for mode in [Mode::Free, Mode::Symmetric] {
            let mut os = Oversampler::new();
            os.set_stages(2);
            let shape = |x: f32| shape_table(&t, mode, x);
            // FNV-1a over the raw f32 bits.
            let h = input.iter().fold(0xcbf29ce484222325u64, |h, &x| {
                os.process(x, &shape).to_bits().to_le_bytes().iter().fold(h, |h, &b| (h ^ b as u64).wrapping_mul(0x100000001b3))
            });
            sums.push(h);
        }
    }
    assert_eq!(sums, EXPECTED_AUDIO_HASHES);
}
#[cfg(target_arch = "x86_64")]
const EXPECTED_AUDIO_HASHES: [u64; 10] = [
    0xccacb4fe9c989697, 0xa3f24d4b01174d2f, 0x043f67b26bd90212, 0x63a9b1c2ac85ed17, 0x10e17969affc1401,
    0x77fc03bbc1e35e86, 0xa204348eaed9e0c4, 0x8dfe2ea569ad273b, 0x101f2966cd037437, 0x3048a4e988d9fa0d,
];
