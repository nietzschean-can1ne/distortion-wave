//! Streaming 1x/2x/4x/8x oversampler: cascade of 2x linear-phase FIR stages.
//!
//! Each stage is a Kaiser-windowed-sinc low-pass (cutoff = old Nyquist) of `2*HALF+1` taps.
//! Upsampling is polyphase (only the non-zero stuffed samples are multiplied); downsampling only
//! computes the kept output samples. Latency is `HALF/2^k` base-rate samples for stage k, which is
//! an integer for every factor because HALF is a multiple of 4.

pub const HALF: usize = 24;
const TAPS: usize = 2 * HALF + 1;
pub const MAX_STAGES: usize = 3;

/// Latency in base-rate samples for `stages` cascaded 2x stages (0..=3).
pub const fn latency_samples(stages: usize) -> usize {
    let mut total = 0;
    let mut k = 0;
    while k < stages {
        total += HALF >> k;
        k += 1;
    }
    total
}

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..50 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
    }
    sum
}

fn design() -> [f32; TAPS] {
    let beta = 9.0;
    let mut h = [0.0f32; TAPS];
    for (n, tap) in h.iter_mut().enumerate() {
        let m = n as f64 - HALF as f64;
        let sinc = if m == 0.0 { 0.5 } else { (std::f64::consts::FRAC_PI_2 * m).sin() / (std::f64::consts::PI * m) };
        let r = m / HALF as f64;
        let w = bessel_i0(beta * (1.0 - r * r).max(0.0).sqrt()) / bessel_i0(beta);
        *tap = (sinc * w) as f32;
    }
    h
}

struct Up {
    hist: [f32; HALF + 1],
    pos: usize,
}

struct Down {
    hist: [f32; TAPS],
    pos: usize,
}

pub struct Oversampler {
    h: [f32; TAPS],
    up: [Up; MAX_STAGES],
    down: [Down; MAX_STAGES],
    stages: usize,
}

impl Oversampler {
    pub fn new() -> Self {
        let up = || Up { hist: [0.0; HALF + 1], pos: 0 };
        let down = || Down { hist: [0.0; TAPS], pos: 0 };
        Self { h: design(), up: [up(), up(), up()], down: [down(), down(), down()], stages: 0 }
    }

    /// Select 2^stages oversampling and clear all filter state.
    pub fn set_stages(&mut self, stages: usize) {
        self.stages = stages.min(MAX_STAGES);
        for u in &mut self.up { u.hist = [0.0; HALF + 1]; }
        for d in &mut self.down { d.hist = [0.0; TAPS]; }
    }

    pub fn latency(&self) -> usize {
        latency_samples(self.stages)
    }

    /// Process one base-rate sample; `shape` runs at the oversampled rate.
    #[inline]
    pub fn process(&mut self, x: f32, shape: &impl Fn(f32) -> f32) -> f32 {
        self.run(0, x, shape)
    }

    fn run(&mut self, level: usize, x: f32, shape: &impl Fn(f32) -> f32) -> f32 {
        if level == self.stages {
            return shape(x);
        }
        // Upsample: two output samples per input (zero-stuffing gain of 2 folded in).
        let u = &mut self.up[level];
        u.pos = if u.pos == 0 { HALF } else { u.pos - 1 };
        u.hist[u.pos] = x;
        let (mut even, mut odd) = (0.0f32, 0.0f32);
        for j in 0..=HALF {
            let s = u.hist[(u.pos + j) % (HALF + 1)];
            even += self.h[2 * j] * s;
            if 2 * j + 1 < TAPS {
                odd += self.h[2 * j + 1] * s;
            }
        }
        let (a, b) = (2.0 * even, 2.0 * odd);
        let ya = self.run(level + 1, a, shape);
        let yb = self.run(level + 1, b, shape);
        // Downsample: filter, keep one of every two.
        let d = &mut self.down[level];
        d.pos = if d.pos == 0 { TAPS - 1 } else { d.pos - 1 };
        d.hist[d.pos] = ya;
        // Keep the even-indexed output so the total delay (2*HALF hi-rate samples) lands on a kept sample.
        let mut acc = 0.0f32;
        for k in 0..TAPS {
            acc += self.h[k] * d.hist[(d.pos + k) % TAPS];
        }
        d.pos = if d.pos == 0 { TAPS - 1 } else { d.pos - 1 };
        d.hist[d.pos] = yb;
        acc
    }
}

impl Default for Oversampler {
    fn default() -> Self {
        Self::new()
    }
}
