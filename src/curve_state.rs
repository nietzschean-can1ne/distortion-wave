//! The curve as plugin state. The lookup table is the source of truth; the point list is one
//! generator for it (the Points tool) and is kept so a drawn curve can be reverted.

use crate::draw::{self, DEFAULT_SMOOTH};
use crate::shaper::{self, Curve, Point, Tables, TABLE_LEN};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

pub struct CurveData {
    /// Last point set. While `drawn` is false the table is exactly the spline through these.
    pub points: Vec<Point>,
    /// Full-resolution table, `TABLE_LEN` entries in [-1,1].
    pub table: Vec<f32>,
    /// The table was edited by a drawing tool and no longer matches `points`.
    pub drawn: bool,
    /// Live-smoothing amount applied to strokes, 0..=1.
    pub smooth: f32,
}

impl CurveData {
    fn regenerate(&mut self) {
        Curve::new(&self.points).fill_table(&mut self.table);
        self.drawn = false;
    }
}

/// Persisted form. V2 stores the table at reduced resolution (513 entries) and only when drawn;
/// a point-driven curve is stored as just its points. V1 is the original bare point list.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
pub enum SavedCurve {
    V2 {
        points: Vec<Point>,
        #[serde(default)]
        table: Option<Vec<f32>>,
        #[serde(default = "default_smooth")]
        smooth: f32,
    },
    V1(Vec<Point>),
}

fn default_smooth() -> f32 {
    DEFAULT_SMOOTH
}

/// Shared between the GUI/state threads (writers, serialized by the mutex) and the audio thread
/// (reads the published [`Tables`] only; never touches the mutex).
pub struct CurveState {
    data: Mutex<CurveData>,
    tables: Arc<Tables>,
}

impl CurveState {
    pub fn new() -> Self {
        let points = shaper::identity();
        let mut data = CurveData { points, table: vec![0.0; TABLE_LEN], drawn: false, smooth: DEFAULT_SMOOTH };
        data.regenerate();
        let tables = Arc::new(Tables::new());
        tables.publish(&data.table);
        Self { data: Mutex::new(data), tables }
    }

    pub fn tables(&self) -> Arc<Tables> {
        self.tables.clone()
    }

    pub fn read<R>(&self, f: impl FnOnce(&CurveData) -> R) -> R {
        f(&self.data.lock().unwrap())
    }

    fn modify(&self, f: impl FnOnce(&mut CurveData)) {
        let mut d = self.data.lock().unwrap();
        f(&mut d);
        for v in d.table.iter_mut() {
            *v = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
        }
        self.tables.publish(&d.table);
    }

    /// Points tool: replace the point set; the table is regenerated from it.
    pub fn set_points(&self, points: &[Point]) {
        self.modify(|d| {
            d.points = shaper::sanitize(points);
            d.regenerate();
        });
    }

    /// Drawing tools: edit the table in place. Detaches the curve from its points.
    pub fn edit_table(&self, f: impl FnOnce(&mut [f32])) {
        self.modify(|d| {
            f(&mut d.table);
            d.drawn = true;
        });
    }

    pub fn set_smooth(&self, amount: f32) {
        self.data.lock().unwrap().smooth = amount.clamp(0.0, 1.0);
    }

    /// One-shot smoothing pass over the whole table.
    pub fn smooth_once(&self) {
        let amount = self.read(|d| d.smooth).max(DEFAULT_SMOOTH);
        self.edit_table(|t| draw::smooth_all(t, draw::sigma_bins(amount)));
    }

    /// Replace the drawn curve with an approximation by control points (lossy). Returns the count.
    pub fn refit(&self) -> usize {
        let mut n = 0;
        self.modify(|d| {
            d.points = shaper::sanitize(&draw::refit(&d.table));
            n = d.points.len();
            d.regenerate();
        });
        n
    }

    /// Throw the drawing away and go back to the last point set.
    pub fn revert(&self) {
        self.modify(|d| d.regenerate());
    }
}

impl Default for CurveState {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> nih_plug::params::persist::PersistentField<'a, SavedCurve> for CurveState {
    fn set(&self, saved: SavedCurve) {
        match saved {
            SavedCurve::V1(points) => self.set_points(&points),
            SavedCurve::V2 { points, table, smooth } => {
                let restored = table.as_deref().and_then(draw::from_store);
                self.modify(|d| {
                    d.points = shaper::sanitize(&points);
                    d.smooth = smooth.clamp(0.0, 1.0);
                    match restored {
                        Some(t) => {
                            d.table = t;
                            d.drawn = true;
                        }
                        None => d.regenerate(),
                    }
                });
            }
        }
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&SavedCurve) -> R,
    {
        let d = self.data.lock().unwrap();
        f(&SavedCurve::V2 {
            points: d.points.clone(),
            table: d.drawn.then(|| draw::to_store(&d.table)),
            smooth: d.smooth,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nih_plug::params::persist::PersistentField;

    fn json(c: &CurveState) -> String {
        c.map(|s| serde_json::to_string(s).unwrap())
    }

    #[test]
    fn point_curve_saves_without_table_and_old_state_loads() {
        let c = CurveState::new();
        c.set_points(&[[-1.0, -1.0], [0.0, 0.3], [1.0, 1.0]]);
        let j = json(&c);
        assert!(j.contains("\"table\":null"));
        let c2 = CurveState::new();
        c2.set(serde_json::from_str(&j).unwrap());
        assert_eq!(c.read(|d| d.table.clone()), c2.read(|d| d.table.clone()));
        // Pre-drawing builds saved a bare point list.
        let c3 = CurveState::new();
        c3.set(serde_json::from_str("[[-1.0,-1.0],[0.0,0.3],[1.0,1.0]]").unwrap());
        assert_eq!(c.read(|d| d.table.clone()), c3.read(|d| d.table.clone()));
    }

    #[test]
    fn drawn_curve_survives_save_restore_and_detaches_from_points() {
        let c = CurveState::new();
        c.set_smooth(0.4);
        c.edit_table(|t| {
            let mut s = draw::Stroke::begin(t, 0.4);
            s.segment([-0.5, 0.7], [0.0, -0.4]);
            s.segment([0.0, -0.4], [0.6, 0.5]);
            s.apply(t);
        });
        assert!(c.read(|d| d.drawn));
        let j = json(&c);
        let c2 = CurveState::new();
        c2.set(serde_json::from_str(&j).unwrap());
        assert!(c2.read(|d| d.drawn));
        let err = c.read(|a| c2.read(|b| a.table.iter().zip(&b.table).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max)));
        assert!(err < 2e-3, "state roundtrip error {err}");
        assert_eq!(c2.read(|d| d.smooth), 0.4);
        // Revert restores the point set; Refit keeps (an approximation of) the drawing.
        let before = c.read(|d| d.table.clone());
        let n = c.refit();
        assert!(!c.read(|d| d.drawn) && n >= 3);
        let refit_err = c.read(|d| d.table.iter().zip(&before).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max));
        assert!(refit_err < 0.1, "refit error {refit_err}");
        c2.revert();
        assert!(!c2.read(|d| d.drawn));
        let ident = crate::shaper::identity_table();
        assert!(c2.read(|d| d.table.iter().zip(&ident).all(|(a, b)| (a - b).abs() < 1e-5)));
    }

    #[test]
    fn bad_saved_table_falls_back_to_points() {
        let c = CurveState::new();
        c.set(SavedCurve::V2 { points: shaper::identity(), table: Some(vec![f32::NAN; 513]), smooth: 0.1 });
        assert!(!c.read(|d| d.drawn));
    }
}
