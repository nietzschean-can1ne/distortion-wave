//! Transfer-curve waveshaping core. No GUI or plugin-framework dependency.
//!
//! * [`Curve`] - ordered control points in [-1,1]², interpolated with a monotone cubic Hermite
//!   spline (Fritsch-Carlson / PCHIP). Unlike Catmull-Rom, it never overshoots the neighbouring
//!   control values and keeps flat segments exactly flat, so a "hard clip" shape really clamps and
//!   a staircase has no ringing between the steps.
//!   It is one generator for the lookup table; the table, not the points, is the source of truth
//!   (see `draw.rs` for the freehand tools).
//! * [`Tables`] / [`Shaper`] - the table published through a seqlock so a non-audio thread can
//!   replace it while the audio thread reads it lock-free, with a short crossfade between versions.

use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::Arc;

/// Lookup table resolution (segments). The table has `TABLE_SIZE + 1` entries.
pub const TABLE_SIZE: usize = 4096;
pub const TABLE_LEN: usize = TABLE_SIZE + 1;
/// Minimum horizontal spacing between neighbouring control points.
pub const MIN_X_GAP: f32 = 0.005;
pub const MAX_POINTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Positive half of the curve is mirrored (odd symmetry) onto the negative half.
    Symmetric,
    /// Whole curve is used as drawn.
    Free,
}

pub type Point = [f32; 2];

/// Make a user-supplied point list safe to evaluate: finite, clamped to the unit square, sorted by
/// x, at least [`MIN_X_GAP`] apart, end points pinned to x = -1 and x = 1.
pub fn sanitize(points: &[Point]) -> Vec<Point> {
    let mut p: Vec<Point> = points
        .iter()
        .filter(|p| p[0].is_finite() && p[1].is_finite())
        .map(|p| [p[0].clamp(-1.0, 1.0), p[1].clamp(-1.0, 1.0)])
        .collect();
    p.sort_by(|a, b| a[0].total_cmp(&b[0]));
    if p.len() < 2 {
        return identity();
    }
    p.truncate(MAX_POINTS);
    let last = p.len() - 1;
    p[0][0] = -1.0;
    p[last][0] = 1.0;
    // Drop interior points that crowd their predecessor or the right end point.
    let mut out: Vec<Point> = Vec::with_capacity(p.len());
    out.push(p[0]);
    for (i, pt) in p.iter().enumerate().skip(1) {
        let prev_x = out[out.len() - 1][0];
        if i == last {
            while out.len() > 1 && 1.0 - out[out.len() - 1][0] < MIN_X_GAP {
                out.pop();
            }
            out.push(*pt);
        } else if pt[0] - prev_x >= MIN_X_GAP && 1.0 - pt[0] >= MIN_X_GAP {
            out.push(*pt);
        }
    }
    out
}

pub fn identity() -> Vec<Point> {
    vec![[-1.0, -1.0], [1.0, 1.0]]
}

/// Evaluated curve: sanitized points plus Fritsch-Carlson tangents.
pub struct Curve {
    pts: Vec<Point>,
    slopes: Vec<f32>,
}

impl Curve {
    pub fn new(points: &[Point]) -> Self {
        let pts = sanitize(points);
        let n = pts.len();
        let secant: Vec<f32> = pts.windows(2).map(|w| (w[1][1] - w[0][1]) / (w[1][0] - w[0][0])).collect();
        let mut m = vec![0.0f32; n];
        m[0] = secant[0];
        m[n - 1] = secant[n - 2];
        for i in 1..n - 1 {
            // Zero tangent at local extrema and flat segments => no overshoot.
            m[i] = if secant[i - 1] * secant[i] <= 0.0 { 0.0 } else { 0.5 * (secant[i - 1] + secant[i]) };
        }
        for i in 0..n - 1 {
            if secant[i] == 0.0 {
                m[i] = 0.0;
                m[i + 1] = 0.0;
            } else {
                let a = m[i] / secant[i];
                let b = m[i + 1] / secant[i];
                let s = a * a + b * b;
                if s > 9.0 {
                    let t = 3.0 / s.sqrt();
                    m[i] = t * a * secant[i];
                    m[i + 1] = t * b * secant[i];
                }
            }
        }
        Self { pts, slopes: m }
    }

    /// Curve value at `x` (clamped to [-1,1]), as drawn (Free mode), clamped to [-1,1].
    pub fn eval(&self, x: f32) -> f32 {
        let x = x.clamp(-1.0, 1.0);
        let i = self.pts.partition_point(|p| p[0] <= x).clamp(1, self.pts.len() - 1) - 1;
        let (p0, p1) = (self.pts[i], self.pts[i + 1]);
        let h = p1[0] - p0[0];
        let t = (x - p0[0]) / h;
        let (t2, t3) = (t * t, t * t * t);
        let y = (2.0 * t3 - 3.0 * t2 + 1.0) * p0[1]
            + (t3 - 2.0 * t2 + t) * h * self.slopes[i]
            + (-2.0 * t3 + 3.0 * t2) * p1[1]
            + (t3 - t2) * h * self.slopes[i + 1];
        y.clamp(-1.0, 1.0)
    }

    /// Evaluate the spline into a lookup table (the Points tool's generator).
    pub fn fill_table(&self, out: &mut [f32]) {
        for (i, v) in out.iter_mut().enumerate() {
            *v = self.eval(-1.0 + 2.0 * i as f32 / TABLE_SIZE as f32);
        }
    }
}

/// Lookup table of the identity curve.
pub fn identity_table() -> Vec<f32> {
    (0..TABLE_LEN).map(|i| -1.0 + 2.0 * i as f32 / TABLE_SIZE as f32).collect()
}

/// Shape one sample through `table`: linear interpolation, hard-clamped to [-1,1]. Symmetric mode
/// mirrors the positive half (odd symmetry) and measures it from the origin so a curve with
/// f(0) != 0 stays continuous at zero (no step) instead of mirroring into a discontinuity.
#[inline]
pub fn shape_table(table: &[f32], mode: Mode, x: f32) -> f32 {
    let lookup = |x: f32| {
        let pos = (x.clamp(-1.0, 1.0) + 1.0) * (0.5 * TABLE_SIZE as f32);
        let i = (pos as usize).min(TABLE_SIZE - 1);
        let frac = pos - i as f32;
        table[i] + (table[i + 1] - table[i]) * frac
    };
    let y = match mode {
        Mode::Free => lookup(x),
        Mode::Symmetric => (lookup(x.abs()) - table[TABLE_SIZE / 2]) * x.signum(),
    };
    y.clamp(-1.0, 1.0)
}

/// Below this the editor shows no DC indicator (drawing noise).
pub const DC_INDICATOR_THRESHOLD: f32 = 1e-3;

/// What digital silence maps to: the value the audio path actually emits for input 0. Display only.
/// In Symmetric mode the shaper measures from the origin, so this is always 0.
pub fn dc_offset(table: &[f32], mode: Mode) -> f32 {
    shape_table(table, mode, 0.0)
}

/// The shared copy of the curve table: written by one non-audio thread at a time, read lock-free
/// by the audio thread. A seqlock makes every read either a complete table or a rejected one, so
/// the audio thread never sees a half-updated curve, never blocks and never allocates.
pub struct Tables {
    seq: AtomicU32,
    data: Vec<AtomicU32>,
}

impl Tables {
    pub fn new() -> Self {
        Self { seq: AtomicU32::new(0), data: identity_table().into_iter().map(|v| AtomicU32::new(v.to_bits())).collect() }
    }

    /// Publish a new table. Allocation-free but must not run concurrently with itself (callers hold
    /// the curve mutex); never needed on the audio thread.
    pub fn publish(&self, table: &[f32]) {
        debug_assert_eq!(table.len(), TABLE_LEN);
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s.wrapping_add(1), Ordering::Relaxed); // odd: write in progress
        fence(Ordering::Release);
        for (slot, v) in self.data.iter().zip(table) {
            slot.store(v.to_bits(), Ordering::Relaxed);
        }
        self.seq.store(s.wrapping_add(2), Ordering::Release);
    }

    /// Copy the table into `out` if it changed since version `seen` and the copy is consistent.
    /// Wait-free; returns the new version.
    fn read(&self, out: &mut [f32], seen: u32) -> Option<u32> {
        let s1 = self.seq.load(Ordering::Acquire);
        if s1 == seen || s1 & 1 == 1 {
            return None;
        }
        for (o, slot) in out.iter_mut().zip(&self.data) {
            *o = f32::from_bits(slot.load(Ordering::Relaxed));
        }
        fence(Ordering::Acquire);
        (self.seq.load(Ordering::Relaxed) == s1).then_some(s1)
    }
}

impl Default for Tables {
    fn default() -> Self {
        Self::new()
    }
}

/// Audio-thread view of [`Tables`]. Keeps private copies (allocated up front) and crossfades from
/// the previous table to a newly published one, so an edit made while audio runs doesn't click.
pub struct Shaper {
    shared: Arc<Tables>,
    seen: u32,
    cur: Box<[f32]>,
    next: Box<[f32]>,
    scratch: Box<[f32]>,
    /// Crossfade position: output = cur * (1 - fade) + next * fade; >= 1 means settled on `next`.
    fade: f32,
    fade_step: f32,
}

impl Shaper {
    pub fn new(shared: Arc<Tables>, fade_samples: f32) -> Self {
        let blank = || vec![0.0f32; TABLE_LEN].into_boxed_slice();
        let mut s = Self { shared, seen: u32::MAX, cur: blank(), next: blank(), scratch: blank(), fade: 1.0, fade_step: 1.0 };
        s.set_fade_samples(fade_samples);
        s.snap();
        s
    }

    pub fn set_fade_samples(&mut self, samples: f32) {
        self.fade_step = 1.0 / samples.max(1.0);
    }

    /// Jump straight to the published table (no crossfade). Spins until it gets a consistent copy,
    /// so only for initialisation, never for the audio callback.
    pub fn snap(&mut self) {
        loop {
            if let Some(seq) = self.shared.read(&mut self.next, u32::MAX) {
                self.seen = seq;
                break;
            }
            std::hint::spin_loop();
        }
        self.fade = 1.0;
    }

    /// Pick up a newly published table, if any (once per block). Wait-free and allocation-free; a
    /// read that races a writer is dropped and retried on the next call.
    pub fn refresh(&mut self) -> bool {
        let Some(seq) = self.shared.read(&mut self.scratch, self.seen) else { return false };
        self.seen = seq;
        if self.fade >= 1.0 {
            std::mem::swap(&mut self.cur, &mut self.next);
        } else {
            // Retarget mid-fade: freeze what is currently audible as the new starting point.
            let a = self.fade;
            for (c, n) in self.cur.iter_mut().zip(self.next.iter()) {
                *c += (n - *c) * a;
            }
        }
        std::mem::swap(&mut self.next, &mut self.scratch);
        self.fade = 0.0;
        true
    }

    /// Advance the crossfade by one host sample; returns the blend factor for [`Self::shape`].
    #[inline]
    pub fn advance(&mut self) -> f32 {
        if self.fade < 1.0 {
            self.fade = (self.fade + self.fade_step).min(1.0);
        }
        self.fade
    }

    #[inline]
    pub fn shape(&self, mode: Mode, blend: f32, x: f32) -> f32 {
        let n = shape_table(&self.next, mode, x);
        if blend >= 1.0 {
            n
        } else {
            let c = shape_table(&self.cur, mode, x);
            c + (n - c) * blend
        }
    }
}

/// Starting-point curves.
pub mod presets {
    use super::Point;

    pub const NAMES: [&str; 5] = ["Identity", "Soft clip", "Hard clip", "Tube (asym.)", "Staircase"];

    pub fn get(index: usize) -> Vec<Point> {
        match index {
            0 => super::identity(),
            1 => sampled(|x| (2.5 * x).tanh() / 2.5f32.tanh()),
            2 => vec![[-1.0, -0.5], [-0.5, -0.5], [-0.45, -0.45], [0.0, 0.0], [0.45, 0.45], [0.5, 0.5], [1.0, 0.5]],
            3 => sampled(|x| if x >= 0.0 { (1.5 * x).tanh() / 1.5f32.tanh() } else { 0.6 * (4.0 * x).tanh() / 4.0f32.tanh() }),
            _ => staircase(8),
        }
    }

    fn sampled(f: impl Fn(f32) -> f32) -> Vec<Point> {
        (0..=16).map(|i| { let x = -1.0 + i as f32 / 8.0; [x, f(x)] }).collect()
    }

    fn staircase(steps: usize) -> Vec<Point> {
        let w = 2.0 / steps as f32;
        let riser = 0.02;
        let mut p = Vec::new();
        for i in 0..steps {
            let level = -1.0 + (2 * i + 1) as f32 / steps as f32;
            let left = -1.0 + i as f32 * w + if i > 0 { riser } else { 0.0 };
            let right = -1.0 + (i + 1) as f32 * w - if i + 1 < steps { riser } else { 0.0 };
            p.push([left, level]);
            p.push([right, level]);
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table_of(points: &[Point]) -> Vec<f32> {
        let mut t = vec![0.0; TABLE_LEN];
        Curve::new(points).fill_table(&mut t);
        t
    }

    #[test]
    fn identity_is_noop() {
        let t = table_of(&identity());
        for mode in [Mode::Free, Mode::Symmetric] {
            for i in -1000..=1000 {
                let x = i as f32 / 1000.0;
                assert!((shape_table(&t, mode, x) - x).abs() < 1e-5, "{mode:?} x={x}");
            }
        }
    }

    #[test]
    fn hard_clip_clamps() {
        let t = table_of(&presets::get(2));
        for mode in [Mode::Free, Mode::Symmetric] {
            assert!((shape_table(&t, mode, 0.2) - 0.2).abs() < 1e-4);
            for x in [0.5f32, 0.7, 1.0, 5.0] {
                assert!((shape_table(&t, mode, x) - 0.5).abs() < 1e-4);
                assert!((shape_table(&t, mode, -x) + 0.5).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn no_overshoot_and_output_bounded() {
        for k in 0..presets::NAMES.len() {
            let c = Curve::new(&presets::get(k));
            let pts = sanitize(&presets::get(k));
            for i in 0..=2000 {
                let x = -1.0 + i as f32 / 1000.0;
                let y = c.eval(x);
                assert!((-1.0..=1.0).contains(&y));
                let j = pts.partition_point(|p| p[0] <= x).clamp(1, pts.len() - 1) - 1;
                let (lo, hi) = (pts[j][1].min(pts[j + 1][1]), pts[j][1].max(pts[j + 1][1]));
                assert!(y >= lo - 1e-5 && y <= hi + 1e-5, "preset {k} x={x} y={y} not within [{lo},{hi}]");
            }
        }
    }

    #[test]
    fn symmetric_is_continuous_at_zero_for_offset_curve() {
        let t = table_of(&[[-1.0, -1.0], [0.4, 0.8], [1.0, 1.0]]);
        assert!(shape_table(&t, Mode::Symmetric, 0.0).abs() < 1e-3);
        assert!(shape_table(&t, Mode::Symmetric, 0.001).abs() < 0.02);
        assert!(shape_table(&t, Mode::Symmetric, -0.001).abs() < 0.02);
    }

    #[test]
    fn symmetric_mirrors_positive_half() {
        let t = table_of(&presets::get(3)); // asymmetric preset
        for i in 1..100 {
            let x = i as f32 / 100.0;
            assert!((shape_table(&t, Mode::Symmetric, -x) + shape_table(&t, Mode::Symmetric, x)).abs() < 1e-5);
        }
        // Free keeps the asymmetry.
        assert!((shape_table(&t, Mode::Free, -0.5) + shape_table(&t, Mode::Free, 0.5)).abs() > 0.05);
    }

    #[test]
    fn sanitize_repairs_bad_input() {
        let p = sanitize(&[[0.5, 3.0], [f32::NAN, 0.0], [-0.2, -0.2], [-0.2, 0.9]]);
        assert!(p.len() >= 2);
        assert_eq!(p[0][0], -1.0);
        assert_eq!(p[p.len() - 1][0], 1.0);
        assert!(p.windows(2).all(|w| w[1][0] - w[0][0] >= MIN_X_GAP * 0.99));
        assert!(p.iter().all(|q| q[1].abs() <= 1.0));
        assert_eq!(sanitize(&[]).len(), 2);
    }
}
