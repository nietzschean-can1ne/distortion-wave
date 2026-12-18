//! Transfer-curve waveshaping core. No GUI or plugin-framework dependency.
//!
//! * [`Curve`] - ordered control points in [-1,1]², interpolated with a monotone cubic Hermite
//!   spline (Fritsch-Carlson / PCHIP). Unlike Catmull-Rom, it never overshoots the neighbouring
//!   control values and keeps flat segments exactly flat, so a "hard clip" shape really clamps and
//!   a staircase has no ringing between the steps.
//! * [`Tables`] - the curve evaluated into lookup tables (one per [`Mode`]) stored in atomics so a
//!   non-audio thread can republish them while the audio thread reads them lock-free.

use std::sync::atomic::{AtomicU32, Ordering};

/// Lookup table resolution (segments). The table has `TABLE_SIZE + 1` entries.
pub const TABLE_SIZE: usize = 4096;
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

    /// Curve value with the bipolar mode applied.
    pub fn eval_mode(&self, x: f32, mode: Mode) -> f32 {
        match mode {
            Mode::Free => self.eval(x),
            // Measure the positive half from the origin so a curve with f(0) != 0 stays continuous
            // (no step at zero) instead of mirroring into a discontinuity.
            Mode::Symmetric => (self.eval(x.abs()) - self.eval(0.0)) * x.signum(),
        }
    }
}

/// Lookup tables for both modes. Written by a non-audio thread, read lock-free by the audio thread.
/// A read racing a write may see a mix of old and new entries for one block; harmless.
pub struct Tables {
    free: Vec<AtomicU32>,
    symmetric: Vec<AtomicU32>,
}

impl Tables {
    pub fn new() -> Self {
        let make = || (0..=TABLE_SIZE).map(|i| AtomicU32::new((-1.0 + 2.0 * i as f32 / TABLE_SIZE as f32).to_bits())).collect();
        Self { free: make(), symmetric: make() }
    }

    /// Re-evaluate both tables from `points`. Allocates; never call from the audio thread.
    pub fn rebuild(&self, points: &[Point]) {
        let curve = Curve::new(points);
        for i in 0..=TABLE_SIZE {
            let x = -1.0 + 2.0 * i as f32 / TABLE_SIZE as f32;
            self.free[i].store(curve.eval_mode(x, Mode::Free).to_bits(), Ordering::Relaxed);
            self.symmetric[i].store(curve.eval_mode(x, Mode::Symmetric).to_bits(), Ordering::Relaxed);
        }
    }

    /// Shape one sample: table lookup with linear interpolation, hard-clamped to [-1,1].
    #[inline]
    pub fn shape(&self, mode: Mode, x: f32) -> f32 {
        let table = match mode {
            Mode::Free => &self.free,
            Mode::Symmetric => &self.symmetric,
        };
        let pos = (x.clamp(-1.0, 1.0) + 1.0) * (0.5 * TABLE_SIZE as f32);
        let i = (pos as usize).min(TABLE_SIZE - 1);
        let frac = pos - i as f32;
        let a = f32::from_bits(table[i].load(Ordering::Relaxed));
        let b = f32::from_bits(table[i + 1].load(Ordering::Relaxed));
        (a + (b - a) * frac).clamp(-1.0, 1.0)
    }
}

impl Default for Tables {
    fn default() -> Self {
        Self::new()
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

    #[test]
    fn identity_is_noop() {
        let t = Tables::new();
        t.rebuild(&identity());
        for mode in [Mode::Free, Mode::Symmetric] {
            for i in -1000..=1000 {
                let x = i as f32 / 1000.0;
                assert!((t.shape(mode, x) - x).abs() < 1e-5, "{mode:?} x={x}");
            }
        }
    }

    #[test]
    fn hard_clip_clamps() {
        let t = Tables::new();
        t.rebuild(&presets::get(2));
        for mode in [Mode::Free, Mode::Symmetric] {
            assert!((t.shape(mode, 0.2) - 0.2).abs() < 1e-4);
            for x in [0.5f32, 0.7, 1.0, 5.0] {
                assert!((t.shape(mode, x) - 0.5).abs() < 1e-4);
                assert!((t.shape(mode, -x) + 0.5).abs() < 1e-4);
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
        let t = Tables::new();
        t.rebuild(&[[-1.0, -1.0], [0.4, 0.8], [1.0, 1.0]]);
        assert!(t.shape(Mode::Symmetric, 0.0).abs() < 1e-3);
        assert!(t.shape(Mode::Symmetric, 0.001).abs() < 0.02);
        assert!(t.shape(Mode::Symmetric, -0.001).abs() < 0.02);
    }

    #[test]
    fn symmetric_mirrors_positive_half() {
        let t = Tables::new();
        t.rebuild(&presets::get(3)); // asymmetric preset
        for i in 1..100 {
            let x = i as f32 / 100.0;
            assert!((t.shape(Mode::Symmetric, -x) + t.shape(Mode::Symmetric, x)).abs() < 1e-5);
        }
        // Free keeps the asymmetry.
        assert!((t.shape(Mode::Free, -0.5) + t.shape(Mode::Free, 0.5)).abs() > 0.05);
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
