//! nietzschean_can1ne Distortion Wave: user-drawable transfer-curve distortion with oversampling.

mod editor;
pub mod oversampling;
pub mod shaper;

use nih_plug::prelude::*;
use nih_plug_egui::EguiState;
use oversampling::Oversampler;
use shaper::{Mode, Point, Tables};
use std::sync::{Arc, Mutex};

/// Curve control points, persisted in plugin state. Editing republishes the lookup tables that the
/// audio thread reads lock-free; the mutex is only ever taken by the GUI/state threads.
pub struct CurveState {
    points: Mutex<Vec<Point>>,
    tables: Arc<Tables>,
}

impl CurveState {
    fn new() -> Self {
        let tables = Arc::new(Tables::new());
        let points = shaper::identity();
        tables.rebuild(&points);
        Self { points: Mutex::new(points), tables }
    }

    pub fn points(&self) -> Vec<Point> {
        self.points.lock().unwrap().clone()
    }

    /// Replace the curve (sanitized) and republish the tables.
    pub fn update(&self, new_points: &[Point]) {
        let clean = shaper::sanitize(new_points);
        self.tables.rebuild(&clean);
        *self.points.lock().unwrap() = clean;
    }
}

impl<'a> nih_plug::params::persist::PersistentField<'a, Vec<Point>> for CurveState {
    fn set(&self, new_value: Vec<Point>) {
        self.update(&new_value);
    }

    fn map<F, R>(&self, f: F) -> R
    where
        F: Fn(&Vec<Point>) -> R,
    {
        f(&self.points.lock().unwrap())
    }
}

#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub enum ShapeMode {
    #[id = "symmetric"]
    Symmetric,
    #[id = "free"]
    Free,
}

#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub enum Oversampling {
    #[id = "1x"]
    #[name = "1x"]
    X1,
    #[id = "2x"]
    #[name = "2x"]
    X2,
    #[id = "4x"]
    #[name = "4x"]
    X4,
    #[id = "8x"]
    #[name = "8x"]
    X8,
}

impl Oversampling {
    fn stages(self) -> usize {
        self as usize
    }
}

#[derive(Params)]
pub struct WaveshaperParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
    #[persist = "curve"]
    curve: CurveState,

    #[id = "drive"]
    drive: FloatParam,
    #[id = "output"]
    output: FloatParam,
    #[id = "mix"]
    mix: FloatParam,
    #[id = "mode"]
    mode: EnumParam<ShapeMode>,
    #[id = "oversampling"]
    oversampling: EnumParam<Oversampling>,
}

impl Default for WaveshaperParams {
    fn default() -> Self {
        let db = |name: &'static str, default: f32, min: f32, max: f32| {
            FloatParam::new(name, default, FloatRange::Linear { min, max })
                .with_unit(" dB")
                .with_step_size(0.1)
                .with_smoother(SmoothingStyle::Linear(20.0))
        };
        Self {
            editor_state: editor::default_state(),
            curve: CurveState::new(),
            drive: db("Drive", 0.0, -12.0, 36.0),
            output: db("Output", 0.0, -24.0, 12.0),
            mix: FloatParam::new("Dry/Wet", 1.0, FloatRange::Linear { min: 0.0, max: 1.0 })
                .with_unit(" %")
                .with_smoother(SmoothingStyle::Linear(20.0))
                .with_value_to_string(formatters::v2s_f32_percentage(0))
                .with_string_to_value(formatters::s2v_f32_percentage()),
            mode: EnumParam::new("Mode", ShapeMode::Symmetric),
            oversampling: EnumParam::new("Oversampling", Oversampling::X4),
        }
    }
}

const DRY_LEN: usize = 64; // power of two > max latency
const _: () = assert!(oversampling::latency_samples(oversampling::MAX_STAGES) < DRY_LEN);

struct Channel {
    os: Oversampler,
    dry: [f32; DRY_LEN],
}

pub struct Waveshaper {
    params: Arc<WaveshaperParams>,
    tables: Arc<Tables>,
    channels: Vec<Channel>,
    write: usize,
    stages: usize,
}

impl Default for Waveshaper {
    fn default() -> Self {
        let params = Arc::new(WaveshaperParams::default());
        let tables = params.curve.tables.clone();
        Self { params, tables, channels: Vec::new(), write: 0, stages: 0 }
    }
}

impl Waveshaper {
    fn set_stages(&mut self, stages: usize) {
        self.stages = stages;
        for ch in &mut self.channels {
            ch.os.set_stages(stages);
            ch.dry = [0.0; DRY_LEN];
        }
    }
}

impl Plugin for Waveshaper {
    const NAME: &'static str = "nietzschean_can1ne Distortion Wave";
    const VENDOR: &'static str = "nietzschean_can1ne";
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");

    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(2),
            main_output_channels: NonZeroU32::new(2),
            ..AudioIOLayout::const_default()
        },
        AudioIOLayout {
            main_input_channels: NonZeroU32::new(1),
            main_output_channels: NonZeroU32::new(1),
            ..AudioIOLayout::const_default()
        },
    ];

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        editor::create(self.params.clone())
    }

    fn initialize(
        &mut self,
        audio_io_layout: &AudioIOLayout,
        _buffer_config: &BufferConfig,
        context: &mut impl InitContext<Self>,
    ) -> bool {
        let n = audio_io_layout.main_input_channels.map_or(0, |c| c.get()) as usize;
        self.channels = (0..n).map(|_| Channel { os: Oversampler::new(), dry: [0.0; DRY_LEN] }).collect();
        // State restore may have replaced the curve; make sure the tables match it.
        self.tables.rebuild(&self.params.curve.points());
        let stages = self.params.oversampling.value().stages();
        self.set_stages(stages);
        context.set_latency_samples(oversampling::latency_samples(stages) as u32);
        true
    }

    fn reset(&mut self) {
        let stages = self.stages;
        self.set_stages(stages);
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        _aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let stages = self.params.oversampling.value().stages();
        if stages != self.stages {
            self.set_stages(stages);
            context.set_latency_samples(oversampling::latency_samples(stages) as u32);
        }
        let latency = oversampling::latency_samples(stages);
        let mode = match self.params.mode.value() {
            ShapeMode::Symmetric => Mode::Symmetric,
            ShapeMode::Free => Mode::Free,
        };
        let tables = &*self.tables;
        let shape = |v: f32| tables.shape(mode, v);

        for mut frame in buffer.iter_samples() {
            let drive = util::db_to_gain(self.params.drive.smoothed.next());
            let out_gain = util::db_to_gain(self.params.output.smoothed.next());
            let mix = self.params.mix.smoothed.next();
            let w = self.write;
            for (sample, ch) in frame.iter_mut().zip(self.channels.iter_mut()) {
                ch.dry[w] = *sample;
                let dry = ch.dry[(w + DRY_LEN - latency) & (DRY_LEN - 1)];
                let wet = ch.os.process(*sample * drive, &shape);
                *sample = (dry + (wet - dry) * mix) * out_gain;
            }
            self.write = (w + 1) & (DRY_LEN - 1);
        }
        ProcessStatus::Normal
    }
}

impl ClapPlugin for Waveshaper {
    const CLAP_ID: &'static str = "com.waveshaper.waveshaper";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Drawable transfer-curve waveshaper");
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[ClapFeature::AudioEffect, ClapFeature::Stereo, ClapFeature::Mono, ClapFeature::Distortion];
}

impl Vst3Plugin for Waveshaper {
    const VST3_CLASS_ID: [u8; 16] = *b"WaveshaperPlugV1";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] = &[Vst3SubCategory::Fx, Vst3SubCategory::Distortion];
}

nih_export_clap!(Waveshaper);
nih_export_vst3!(Waveshaper);
