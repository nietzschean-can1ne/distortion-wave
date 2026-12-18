//! egui editor: transfer-curve drawing surface plus parameter controls.

use crate::shaper::{presets, Curve, Mode, Point, MAX_POINTS, MIN_X_GAP};
use crate::{Oversampling, ShapeMode, WaveshaperParams};
use nih_plug::prelude::*;
use nih_plug_egui::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};
use nih_plug_egui::{create_egui_editor, widgets, EguiState};
use std::sync::Arc;

const HIT_RADIUS: f32 = 9.0;

pub fn default_state() -> Arc<EguiState> {
    EguiState::from_size(520, 700)
}

#[derive(Default)]
struct UiState {
    dragging: Option<usize>,
}

pub fn create(params: Arc<WaveshaperParams>) -> Option<Box<dyn Editor>> {
    create_egui_editor(
        params.editor_state.clone(),
        UiState::default(),
        |_, _| {},
        move |ctx, setter, state| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Presets:");
                    for (i, name) in presets::NAMES.iter().enumerate() {
                        if ui.button(*name).clicked() {
                            params.curve.update(&presets::get(i));
                            state.dragging = None;
                        }
                    }
                });
                ui.add_space(4.0);
                let side = ui.available_width().min(420.0);
                ui.vertical_centered(|ui| curve_editor(ui, &params, state, side));
                ui.add_space(6.0);
                ui.label("Click empty space: add point. Drag: move. Right-click or double-click a point: remove.");
                ui.separator();

                slider(ui, "Drive", &params.drive, setter);
                slider(ui, "Output", &params.output, setter);
                slider(ui, "Dry/Wet", &params.mix, setter);
                ui.horizontal(|ui| {
                    ui.label("Mode");
                    for m in [ShapeMode::Symmetric, ShapeMode::Free] {
                        let label = if m == ShapeMode::Symmetric { "Symmetric" } else { "Free" };
                        if ui.selectable_label(params.mode.value() == m, label).clicked() {
                            set_param(setter, &params.mode, m);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Oversampling");
                    for (o, label) in [(Oversampling::X1, "1x"), (Oversampling::X2, "2x"), (Oversampling::X4, "4x"), (Oversampling::X8, "8x")] {
                        if ui.selectable_label(params.oversampling.value() == o, label).clicked() {
                            set_param(setter, &params.oversampling, o);
                        }
                    }
                });
            });
        },
    )
}

fn slider<P: Param>(ui: &mut egui::Ui, label: &str, param: &P, setter: &ParamSetter) {
    ui.horizontal(|ui| {
        ui.add_sized([80.0, 18.0], egui::Label::new(label));
        ui.add(widgets::ParamSlider::for_param(param, setter).with_width(300.0));
    });
}

fn set_param<P: Param>(setter: &ParamSetter, param: &P, value: P::Plain) {
    setter.begin_set_parameter(param);
    setter.set_parameter(param, value);
    setter.end_set_parameter(param);
}

fn curve_editor(ui: &mut egui::Ui, params: &WaveshaperParams, state: &mut UiState, side: f32) {
    let (response, painter) = ui.allocate_painter(Vec2::splat(side), Sense::click_and_drag());
    let rect = response.rect;
    let to_screen = |p: Point| Pos2::new(rect.left() + (p[0] + 1.0) * 0.5 * rect.width(), rect.bottom() - (p[1] + 1.0) * 0.5 * rect.height());
    let to_curve = |p: Pos2| -> Point {
        [
            ((p.x - rect.left()) / rect.width() * 2.0 - 1.0).clamp(-1.0, 1.0),
            ((rect.bottom() - p.y) / rect.height() * 2.0 - 1.0).clamp(-1.0, 1.0),
        ]
    };

    let mut points = params.curve.points();
    let hit = |pos: Pos2, pts: &[Point]| pts.iter().position(|p| to_screen(*p).distance(pos) <= HIT_RADIUS);
    let mut changed = false;

    if response.drag_started_by(egui::PointerButton::Primary) {
        state.dragging = response.interact_pointer_pos().and_then(|p| hit(p, &points));
    }
    if let (Some(i), true, Some(pos)) = (state.dragging, response.dragged(), response.interact_pointer_pos()) {
        if i < points.len() {
            let target = to_curve(pos);
            let last = points.len() - 1;
            points[i][1] = target[1];
            if i != 0 && i != last {
                points[i][0] = target[0].clamp(points[i - 1][0] + MIN_X_GAP, points[i + 1][0] - MIN_X_GAP);
            }
            changed = true;
        }
    }
    if response.drag_stopped() {
        state.dragging = None;
    }
    if let Some(pos) = response.interact_pointer_pos() {
        let target = hit(pos, &points);
        let removable = |i: usize, n: usize| i != 0 && i != n - 1 && n > 2;
        if response.secondary_clicked() || response.double_clicked() {
            if let Some(i) = target.filter(|&i| removable(i, points.len())) {
                points.remove(i);
                changed = true;
            }
        } else if response.clicked() && target.is_none() && points.len() < MAX_POINTS {
            points.push(to_curve(pos));
            changed = true;
        }
    }
    if changed {
        params.curve.update(&points);
        points = params.curve.points();
    }

    // Drawing.
    painter.rect_filled(rect, 4.0, Color32::from_gray(24));
    let grid = Stroke::new(1.0, Color32::from_gray(45));
    for k in 0..=4 {
        let t = k as f32 / 4.0;
        painter.line_segment([Pos2::new(rect.left() + t * rect.width(), rect.top()), Pos2::new(rect.left() + t * rect.width(), rect.bottom())], grid);
        painter.line_segment([Pos2::new(rect.left(), rect.top() + t * rect.height()), Pos2::new(rect.right(), rect.top() + t * rect.height())], grid);
    }
    let axis = Stroke::new(1.5, Color32::from_gray(70));
    painter.line_segment([to_screen([0.0, -1.0]), to_screen([0.0, 1.0])], axis);
    painter.line_segment([to_screen([-1.0, 0.0]), to_screen([1.0, 0.0])], axis);
    // Identity reference.
    painter.line_segment([to_screen([-1.0, -1.0]), to_screen([1.0, 1.0])], Stroke::new(1.0, Color32::from_gray(110)));

    let symmetric = params.mode.value() == ShapeMode::Symmetric;
    let mode = if symmetric { Mode::Symmetric } else { Mode::Free };
    let curve = Curve::new(&points);
    let line: Vec<Pos2> = (0..=256).map(|i| { let x = -1.0 + i as f32 / 128.0; to_screen([x, curve.eval_mode(x, mode)]) }).collect();
    painter.add(egui::Shape::line(line, Stroke::new(2.5, Color32::from_rgb(255, 170, 40))));

    for p in &points {
        let inert = symmetric && p[0] < 0.0; // negative half is mirrored, not used
        let color = if inert { Color32::from_gray(90) } else { Color32::from_rgb(255, 220, 140) };
        painter.circle_filled(to_screen(*p), 5.0, color);
        painter.circle_stroke(to_screen(*p), 5.0, Stroke::new(1.0, Color32::BLACK));
    }
}
