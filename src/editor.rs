//! egui editor: transfer-curve drawing surface plus parameter controls.

use crate::draw::{self, Stroke};
use crate::shaper::{dc_offset, presets, DC_INDICATOR_THRESHOLD, shape_table, Mode, Point, MAX_POINTS, MIN_X_GAP, TABLE_SIZE};
use crate::{Oversampling, ShapeMode, WaveshaperParams};
use nih_plug::prelude::*;
use nih_plug_egui::egui::{self, Color32, Pos2, Sense, Stroke as Stroke_, Vec2};
use nih_plug_egui::{create_egui_editor, widgets, EguiState};
use std::sync::Arc;

const HIT_RADIUS: f32 = 9.0;

pub fn default_state() -> Arc<EguiState> {
    EguiState::from_size(520, 700)
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tool {
    /// Control points through a monotone spline (the original editor).
    #[default]
    Points,
    /// Freehand: dragging writes the table directly.
    Pencil,
    /// Press at A, release at B: writes the straight segment between them.
    Line,
}

#[derive(Default)]
struct UiState {
    tool: Tool,
    dragging: Option<usize>,
    /// Active Pencil stroke and the previous pointer position along it.
    stroke: Option<Stroke>,
    prev: Option<Point>,
    /// Line tool: where the press happened.
    line_start: Option<Point>,
    /// Symmetric mode: the curve's value at zero when the gesture started (see `to_table`).
    sym_offset: f32,
}

impl UiState {
    fn reset_gesture(&mut self) {
        self.dragging = None;
        self.stroke = None;
        self.prev = None;
        self.line_start = None;
    }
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
                            params.curve.set_points(&presets::get(i));
                            state.reset_gesture();
                        }
                    }
                });
                ui.add_space(4.0);
                tool_bar(ui, &params, state);
                ui.add_space(4.0);
                let side = ui.available_width().min(420.0);
                ui.vertical_centered(|ui| curve_editor(ui, &params, state, side));
                ui.add_space(6.0);
                ui.label(match state.tool {
                    Tool::Points => "Click empty space: add point. Drag: move. Right-click or double-click a point: remove.",
                    Tool::Pencil => "Drag to draw the curve freehand. In Symmetric mode, drawing on either half writes the mirrored positive half.",
                    Tool::Line => "Press, drag, release to draw a straight line. Hold Shift for horizontal, vertical or 45 degrees.",
                });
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

fn tool_bar(ui: &mut egui::Ui, params: &WaveshaperParams, state: &mut UiState) {
    ui.horizontal(|ui| {
        ui.label("Tool:");
        for (tool, label) in [(Tool::Points, "Points"), (Tool::Pencil, "Pencil"), (Tool::Line, "Line")] {
            if ui.selectable_label(state.tool == tool, label).clicked() && state.tool != tool {
                state.tool = tool;
                state.reset_gesture();
            }
        }
        ui.separator();
        ui.label("Smooth");
        let mut amount = params.curve.read(|d| d.smooth);
        if ui.add(egui::Slider::new(&mut amount, 0.0..=1.0).show_value(false)).changed() {
            params.curve.set_smooth(amount);
        }
        if ui.button("Smooth").on_hover_text("Run one smoothing pass over the whole curve").clicked() {
            params.curve.smooth_once();
        }
    });
    // Back on Points with a hand-drawn curve: it can't be edited as points without a choice.
    if state.tool == Tool::Points && params.curve.read(|d| d.drawn) {
        let n_prev = params.curve.read(|d| d.points.len());
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(Color32::from_rgb(255, 200, 90), "This curve was drawn, not made of points.");
            if ui.button("Refit").on_hover_text("Approximate the drawing with up to 64 control points (lossy)").clicked() {
                params.curve.refit();
            }
            ui.label("= approximate the drawing with points.");
            if ui.button("Revert").on_hover_text("Discard the drawing and restore the previous point set").clicked() {
                params.curve.revert();
            }
            ui.label(format!("= discard the drawing, restore the last {n_prev} points."));
        });
    }
}

/// Map a pointer position into table space. In Symmetric mode only the positive half of the table
/// is used (the negative half is its odd mirror measured from the origin), so a stroke on either
/// side is reflected through the origin onto the positive half and shifted by f(0).
fn to_table(p: Point, symmetric: bool, offset: f32) -> Point {
    if !symmetric {
        return p;
    }
    let (x, y) = if p[0] < 0.0 { (-p[0], -p[1]) } else { (p[0], p[1]) };
    [x, (y + offset).clamp(-1.0, 1.0)]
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
    let symmetric = params.mode.value() == ShapeMode::Symmetric;
    let mode = if symmetric { Mode::Symmetric } else { Mode::Free };
    let drawn = params.curve.read(|d| d.drawn);

    match state.tool {
        Tool::Points if !drawn => {
            let mut points = params.curve.read(|d| d.points.clone());
            if edit_points(&response, &mut points, state, &to_screen, &to_curve) {
                params.curve.set_points(&points);
            }
        }
        Tool::Points => {}
        Tool::Pencil => {
            if response.drag_started_by(egui::PointerButton::Primary) {
                state.sym_offset = params.curve.read(|d| d.table[TABLE_SIZE / 2]);
                let start = ui.input(|i| i.pointer.press_origin()).or(response.interact_pointer_pos());
                state.prev = start.map(to_curve).map(|p| to_table(p, symmetric, state.sym_offset));
                state.stroke = Some(params.curve.read(|d| Stroke::begin(&d.table, d.smooth)));
            }
            if let (true, Some(pos), Some(stroke)) = (response.dragged(), response.interact_pointer_pos(), state.stroke.as_mut()) {
                let p = to_table(to_curve(pos), symmetric, state.sym_offset);
                stroke.segment(state.prev.unwrap_or(p), p);
                state.prev = Some(p);
                params.curve.edit_table(|t| stroke.apply(t));
            }
            if response.drag_stopped() {
                state.reset_gesture();
            }
        }
        Tool::Line => {
            if response.drag_started_by(egui::PointerButton::Primary) {
                state.sym_offset = params.curve.read(|d| d.table[TABLE_SIZE / 2]);
                let start = ui.input(|i| i.pointer.press_origin()).or(response.interact_pointer_pos());
                state.line_start = start.map(to_curve);
            }
            if let (Some(a), Some(pos)) = (state.line_start, response.interact_pointer_pos()) {
                let mut b = to_curve(pos);
                if ui.input(|i| i.modifiers.shift) {
                    b = draw::constrain(a, b);
                }
                state.prev = Some(b);
                if response.drag_stopped() {
                    let (ta, tb) = (to_table(a, symmetric, state.sym_offset), to_table(b, symmetric, state.sym_offset));
                    let smooth = params.curve.read(|d| d.smooth);
                    params.curve.edit_table(|t| {
                        let mut stroke = Stroke::begin(t, smooth);
                        stroke.segment(ta, tb);
                        stroke.apply(t);
                    });
                }
            }
            if response.drag_stopped() {
                state.reset_gesture();
            }
        }
    }

    // Drawing.
    let (points, table, drawn) = params.curve.read(|d| (d.points.clone(), d.table.clone(), d.drawn));
    painter.rect_filled(rect, 4.0, Color32::from_gray(24));
    let grid = Stroke_::new(1.0, Color32::from_gray(45));
    for k in 0..=4 {
        let t = k as f32 / 4.0;
        painter.line_segment([Pos2::new(rect.left() + t * rect.width(), rect.top()), Pos2::new(rect.left() + t * rect.width(), rect.bottom())], grid);
        painter.line_segment([Pos2::new(rect.left(), rect.top() + t * rect.height()), Pos2::new(rect.right(), rect.top() + t * rect.height())], grid);
    }
    let axis = Stroke_::new(1.5, Color32::from_gray(70));
    painter.line_segment([to_screen([0.0, -1.0]), to_screen([0.0, 1.0])], axis);
    painter.line_segment([to_screen([-1.0, 0.0]), to_screen([1.0, 0.0])], axis);
    // Identity reference.
    painter.line_segment([to_screen([-1.0, -1.0]), to_screen([1.0, 1.0])], Stroke_::new(1.0, Color32::from_gray(110)));

    let line: Vec<Pos2> = (0..=256).map(|i| { let x = -1.0 + i as f32 / 128.0; to_screen([x, shape_table(&table, mode, x)]) }).collect();
    painter.add(egui::Shape::line(line, Stroke_::new(2.5, Color32::from_rgb(255, 170, 40))));

    // DC indicator: what digital silence maps to (the effective f(0) the audio path uses).
    let dc = dc_offset(&table, mode);
    if dc.abs() > DC_INDICATOR_THRESHOLD {
        let warn = Color32::from_rgb(255, 80, 60);
        let c = to_screen([0.0, dc]);
        painter.circle_filled(c, 6.0, warn);
        painter.circle_stroke(c, 8.5, Stroke_::new(1.5, warn));
        painter.text(c + egui::vec2(12.0, 0.0), egui::Align2::LEFT_CENTER, format!("DC {dc:+.2}"), egui::FontId::proportional(13.0), warn);
    }

    if let (Tool::Line, Some(a), Some(b)) = (state.tool, state.line_start, state.prev) {
        painter.line_segment([to_screen(a), to_screen(b)], Stroke_::new(1.5, Color32::from_rgb(110, 200, 255)));
    }

    if state.tool == Tool::Points && !drawn {
        for p in &points {
            let inert = symmetric && p[0] < 0.0; // negative half is mirrored, not used
            let color = if inert { Color32::from_gray(90) } else { Color32::from_rgb(255, 220, 140) };
            painter.circle_filled(to_screen(*p), 5.0, color);
            painter.circle_stroke(to_screen(*p), 5.0, Stroke_::new(1.0, Color32::BLACK));
        }
    }
}

/// The Points tool's mouse handling. Returns true if `points` changed.
fn edit_points(
    response: &egui::Response,
    points: &mut Vec<Point>,
    state: &mut UiState,
    to_screen: &dyn Fn(Point) -> Pos2,
    to_curve: &dyn Fn(Pos2) -> Point,
) -> bool {
    let hit = |pos: Pos2, pts: &[Point]| pts.iter().position(|p| to_screen(*p).distance(pos) <= HIT_RADIUS);
    let mut changed = false;

    if response.drag_started_by(egui::PointerButton::Primary) {
        state.dragging = response.interact_pointer_pos().and_then(|p| hit(p, points));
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
        let target = hit(pos, points);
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
    changed
}
