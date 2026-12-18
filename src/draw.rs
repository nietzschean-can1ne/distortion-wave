//! Table-editing tools. The lookup table is the source of truth; everything here writes into it
//! (or derives something from it). Pure functions on slices, no GUI or plugin dependency.

use crate::shaper::{Point, MAX_POINTS, MIN_X_GAP, TABLE_LEN, TABLE_SIZE};

/// Resolution of the persisted table: 512 segments, linearly spaced; cubic-interpolated back up.
pub const STORE_SIZE: usize = 512;
const STORE_STRIDE: usize = TABLE_SIZE / STORE_SIZE;

/// Gaussian sigma (in table bins) at full Smooth amount. 96 bins = 0.047 in x, ~10 px in a 420 px editor.
pub const MAX_SIGMA_BINS: f32 = 96.0;
/// Default Smooth amount: sigma 48 bins (0.023 in x, ~5 px of the editor, about two mouse steps).
/// Chosen from `sweep_smoothing_amount` in `tests/dsp.rs`: on a jittery freehand stroke at 8x
/// oversampling, non-harmonic energy falls -45 dB (raw) -> -67 dB (0.5), within ~7 dB of a smooth
/// soft-clip spline (-73); beyond ~0.6 the gain flattens while the shape visibly rounds off.
pub const DEFAULT_SMOOTH: f32 = 0.5;
/// Tolerance (curve units) at which [`refit`] stops adding points.
pub const REFIT_TOLERANCE: f32 = 0.004;

pub fn sigma_bins(amount: f32) -> f32 {
    amount.clamp(0.0, 1.0) * MAX_SIGMA_BINS
}

fn bin_pos(x: f32) -> f32 {
    (x.clamp(-1.0, 1.0) + 1.0) * 0.5 * TABLE_SIZE as f32
}

/// Write the straight segment `a -> b` into the table bins it spans, in direction of travel (so a
/// stroke that doubles back is last-write-wins per bin). Interpolates linearly, so input that is
/// coarser than the table leaves no gaps; if no bin centre lies between the points, the nearest
/// bin to `b` gets `b`'s value. y is clamped to [-1,1]. Returns the written bin range.
pub fn write_segment(table: &mut [f32], a: Point, b: Point) -> Option<(usize, usize)> {
    if !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite()) {
        return None;
    }
    let (pa, pb) = (bin_pos(a[0]), bin_pos(b[0]));
    let first = pa.min(pb).ceil() as usize;
    let last = (pa.max(pb).floor() as usize).min(TABLE_SIZE);
    if first > last {
        let i = (pb.round() as usize).min(TABLE_SIZE);
        table[i] = b[1].clamp(-1.0, 1.0);
        return Some((i, i));
    }
    let span = pb - pa;
    let mut put = |i: usize| {
        let t = if span.abs() < 1e-6 { 1.0 } else { (i as f32 - pa) / span };
        table[i] = (a[1] + (b[1] - a[1]) * t).clamp(-1.0, 1.0);
    };
    if pa <= pb {
        (first..=last).for_each(&mut put);
    } else {
        (first..=last).rev().for_each(&mut put);
    }
    Some((first, last))
}

/// Gaussian-smooth `src` into `dst` for bins `from..=to`. Edges use point reflection about the end
/// point (`y[-k] = 2*y[0] - y[k]`), which preserves end values and straight lines exactly.
pub fn smooth_range(src: &[f32], dst: &mut [f32], sigma: f32, from: usize, to: usize) {
    let n = TABLE_LEN;
    if sigma < 0.25 {
        dst[from..=to].copy_from_slice(&src[from..=to]);
        return;
    }
    let r = (3.0 * sigma).ceil() as usize;
    let w: Vec<f32> = (0..=r).map(|k| (-((k * k) as f32) / (2.0 * sigma * sigma)).exp()).collect();
    let norm = w[0] + 2.0 * w[1..].iter().sum::<f32>();
    let at = |i: isize| -> f32 {
        if i < 0 {
            2.0 * src[0] - src[(-i as usize).min(n - 1)]
        } else if i as usize > n - 1 {
            2.0 * src[n - 1] - src[(2 * (n - 1) - i as usize).max(0)]
        } else {
            src[i as usize]
        }
    };
    for j in from..=to {
        let mut acc = w[0] * src[j];
        for (k, wk) in w.iter().enumerate().skip(1) {
            acc += wk * (at(j as isize + k as isize) + at(j as isize - k as isize));
        }
        dst[j] = (acc / norm).clamp(-1.0, 1.0);
    }
}

/// One-shot smoothing pass over the whole table.
pub fn smooth_all(table: &mut [f32], sigma: f32) {
    let src = table.to_vec();
    smooth_range(&src, table, sigma, 0, TABLE_LEN - 1);
}

/// A drawing stroke (Pencil drag or Line segment). Raw writes accumulate in `input`; the table gets
/// `input` smoothed only around the touched bins, so live smoothing is idempotent (re-smoothing
/// the same region every frame never over-blurs) and untouched parts of the curve stay as they were.
pub struct Stroke {
    input: Vec<f32>,
    lo: usize,
    hi: usize,
    sigma: f32,
}

impl Stroke {
    pub fn begin(table: &[f32], smooth_amount: f32) -> Self {
        Self { input: table.to_vec(), lo: usize::MAX, hi: 0, sigma: sigma_bins(smooth_amount) }
    }

    pub fn segment(&mut self, a: Point, b: Point) {
        if let Some((l, h)) = write_segment(&mut self.input, a, b) {
            self.lo = self.lo.min(l);
            self.hi = self.hi.max(h);
        }
    }

    /// Push the stroke into `table` (smoothed around what was drawn).
    pub fn apply(&self, table: &mut [f32]) {
        if self.lo > self.hi {
            return;
        }
        let r = (3.0 * self.sigma).ceil() as usize;
        let (from, to) = (self.lo.saturating_sub(r), (self.hi + r).min(TABLE_LEN - 1));
        smooth_range(&self.input, table, self.sigma, from, to);
    }
}

/// Shift-constrain for the Line tool: snap `b` so `a -> b` is horizontal, vertical or 45 degrees,
/// keeping it inside the unit square.
pub fn constrain(a: Point, b: Point) -> Point {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let step = std::f32::consts::FRAC_PI_4;
    let ang = (dy.atan2(dx) / step).round() * step;
    let u = [ang.cos(), ang.sin()];
    let mut t = dx * u[0] + dy * u[1];
    for axis in 0..2 {
        if u[axis].abs() > 1e-4 {
            let limit = if u[axis] * t > 0.0 { 1.0 - a[axis] * u[axis].signum() } else { 1.0 + a[axis] * u[axis].signum() };
            t = t.signum() * t.abs().min(limit / u[axis].abs());
        }
    }
    [a[0] + u[0] * t, a[1] + u[1] * t]
}

/// Approximate the table with at most [`MAX_POINTS`] control points: greedy Douglas-Peucker style
/// refinement (repeatedly add the table sample furthest from the current polyline) until every
/// sample is within [`REFIT_TOLERANCE`], respecting the minimum point spacing.
pub fn refit(table: &[f32]) -> Vec<Point> {
    let min_gap = (MIN_X_GAP * TABLE_SIZE as f32 * 0.5).ceil() as usize + 1;
    let mut sel = vec![0usize, TABLE_LEN - 1];
    while sel.len() < MAX_POINTS {
        let mut best = (REFIT_TOLERANCE, None);
        for w in sel.windows(2) {
            let (lo, hi) = (w[0], w[1]);
            for i in lo + min_gap..hi.saturating_sub(min_gap - 1) {
                let t = (i - lo) as f32 / (hi - lo) as f32;
                let dev = (table[i] - (table[lo] + (table[hi] - table[lo]) * t)).abs();
                if dev > best.0 {
                    best = (dev, Some(i));
                }
            }
        }
        match best.1 {
            Some(i) => {
                let pos = sel.partition_point(|&s| s < i);
                sel.insert(pos, i);
            }
            None => break,
        }
    }
    let to_points = |sel: &[usize]| -> Vec<Point> {
        sel.iter().map(|&i| [-1.0 + 2.0 * i as f32 / TABLE_SIZE as f32, table[i]]).collect()
    };
    // f(0) is what digital silence maps to, so the fit must not move it: the spline between knots
    // can overshoot (measured 0.024 on a curve with f(0) = 0). Pin the centre bin if it drifted.
    let mid = TABLE_SIZE / 2;
    let drift = (crate::shaper::Curve::new(&crate::shaper::sanitize(&to_points(&sel))).eval(0.0) - table[mid]).abs();
    if drift > 1e-4 && sel.len() < MAX_POINTS && !sel.contains(&mid) {
        let pos = sel.partition_point(|&s| s < mid);
        sel.insert(pos, mid);
    }
    to_points(&sel)
}

/// Reduce a table to its persisted form (every 8th sample).
pub fn to_store(table: &[f32]) -> Vec<f32> {
    (0..=STORE_SIZE).map(|i| table[i * STORE_STRIDE]).collect()
}

/// Rebuild a full table from the persisted form with Catmull-Rom interpolation. `None` if the data
/// is malformed.
pub fn from_store(store: &[f32]) -> Option<Vec<f32>> {
    if store.len() != STORE_SIZE + 1 || store.iter().any(|v| !v.is_finite()) {
        return None;
    }
    let s = |i: isize| -> f32 {
        if i < 0 {
            2.0 * store[0] - store[(-i as usize).min(STORE_SIZE)]
        } else if i as usize > STORE_SIZE {
            2.0 * store[STORE_SIZE] - store[(2 * STORE_SIZE).saturating_sub(i as usize)]
        } else {
            store[i as usize]
        }
    };
    Some(
        (0..TABLE_LEN)
            .map(|j| {
                let i = (j / STORE_STRIDE).min(STORE_SIZE - 1) as isize;
                let t = (j - i as usize * STORE_STRIDE) as f32 / STORE_STRIDE as f32;
                let (p0, p1, p2, p3) = (s(i - 1), s(i), s(i + 1), s(i + 2));
                let y = 0.5
                    * (2.0 * p1
                        + (p2 - p0) * t
                        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t
                        + (3.0 * p1 - p0 - 3.0 * p2 + p3) * t * t * t);
                y.clamp(-1.0, 1.0)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident() -> Vec<f32> {
        (0..TABLE_LEN).map(|i| -1.0 + 2.0 * i as f32 / TABLE_SIZE as f32).collect()
    }

    #[test]
    fn fast_stroke_leaves_no_gaps_and_is_linear() {
        let mut t = vec![9.0; TABLE_LEN];
        write_segment(&mut t, [-0.8, -0.5], [0.6, 0.9]).unwrap();
        let lo = bin_pos(-0.8).ceil() as usize;
        let hi = bin_pos(0.6).floor() as usize;
        for i in lo..=hi {
            let x = -1.0 + 2.0 * i as f32 / TABLE_SIZE as f32;
            let want = -0.5 + (x + 0.8) / 1.4 * 1.4;
            assert!((t[i] - want).abs() < 1e-3, "bin {i}");
        }
        assert_eq!(t[lo - 1], 9.0);
        assert_eq!(t[hi + 1], 9.0);
    }

    #[test]
    fn stroke_clamps_and_doubling_back_is_last_write_wins() {
        let mut t = ident();
        write_segment(&mut t, [-0.2, 5.0], [0.2, -5.0]).unwrap();
        assert!(t.iter().all(|v| v.abs() <= 1.0));
        // Forward then back over the same x range: second pass wins.
        let mut t = ident();
        write_segment(&mut t, [-0.5, 0.5], [0.5, 0.5]).unwrap();
        write_segment(&mut t, [0.5, -0.5], [-0.5, -0.5]).unwrap();
        assert!((t[TABLE_SIZE / 2] + 0.5).abs() < 1e-6);
        // Sub-bin move still writes something; non-finite input is ignored.
        let mut t = ident();
        assert!(write_segment(&mut t, [0.10001, 0.3], [0.10002, 0.3]).is_some());
        assert!(write_segment(&mut t, [f32::NAN, 0.3], [0.1, 0.3]).is_none());
    }

    #[test]
    fn smoothing_keeps_lines_and_ends_and_kills_jitter() {
        let mut t = ident();
        smooth_all(&mut t, 40.0);
        for (i, v) in t.iter().enumerate() {
            let want = -1.0 + 2.0 * i as f32 / TABLE_SIZE as f32;
            assert!((v - want).abs() < 1e-3, "bin {i}: {v} vs {want}");
        }
        let mut j: Vec<f32> = (0..TABLE_LEN).map(|i| if (i / 4) % 2 == 0 { 0.3 } else { -0.3 }).collect();
        smooth_all(&mut j, 24.0);
        assert!(j[100..TABLE_LEN - 100].iter().all(|v| v.abs() < 0.05)); // ends are pinned by design
    }

    #[test]
    fn stroke_smoothing_is_local_and_idempotent() {
        let base = ident();
        let mut s = Stroke::begin(&base, DEFAULT_SMOOTH);
        s.segment([0.0, 0.8], [0.3, -0.8]);
        let mut a = base.clone();
        s.apply(&mut a);
        let mut b = a.clone();
        s.apply(&mut b);
        assert_eq!(a, b);
        assert_eq!(a[0], base[0]); // far away untouched
        assert_eq!(a[TABLE_LEN - 1], base[TABLE_LEN - 1]);
        assert!(a[TABLE_SIZE / 2] != base[TABLE_SIZE / 2]);
    }

    #[test]
    fn constrain_snaps_to_axes_and_diagonals() {
        let a = [0.0, 0.0];
        let h = constrain(a, [0.6, 0.1]);
        assert!(h[1].abs() < 1e-5 && (h[0] - 0.6).abs() < 0.02);
        let v = constrain(a, [0.05, 0.7]);
        assert!(v[0].abs() < 0.06 && v[1] > 0.6);
        let d = constrain(a, [0.5, 0.4]);
        assert!((d[0] - d[1]).abs() < 1e-5);
        let c = constrain([0.5, 0.5], [3.0, 3.0]);
        assert!(c[0] <= 1.0 + 1e-5 && c[1] <= 1.0 + 1e-5 && (c[0] - c[1]).abs() < 1e-5);
    }

    #[test]
    fn refit_stays_within_budget_and_close() {
        let t: Vec<f32> = (0..TABLE_LEN).map(|i| ((-1.0 + 2.0 * i as f32 / TABLE_SIZE as f32) * 6.0).sin() * 0.8).collect();
        let pts = refit(&t);
        assert!(pts.len() <= MAX_POINTS && pts.len() > 4);
        let curve = crate::shaper::Curve::new(&pts);
        let err = (0..TABLE_LEN)
            .map(|i| (curve.eval(-1.0 + 2.0 * i as f32 / TABLE_SIZE as f32) - t[i]).abs())
            .fold(0.0f32, f32::max);
        assert!(err < 0.05, "max error {err} with {} points", pts.len());
        assert_eq!(refit(&ident()).len(), 2);
    }

    #[test]
    fn store_roundtrip_of_smooth_curve_is_accurate() {
        let t: Vec<f32> = (0..TABLE_LEN).map(|i| ((-1.0 + 2.0 * i as f32 / TABLE_SIZE as f32) * 3.0).sin() * 0.9).collect();
        let s = to_store(&t);
        assert_eq!(s.len(), STORE_SIZE + 1);
        let back = from_store(&s).unwrap();
        let err = t.iter().zip(&back).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 1e-3, "roundtrip error {err}");
        assert!(from_store(&s[..10]).is_none());
    }
}
