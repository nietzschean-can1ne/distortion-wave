//! Distortion Wave: user-drawable transfer-curve distortion with oversampling.

pub mod curve_state;
pub mod draw;
mod editor;
pub mod oversampling;
pub mod shaper;

use nih_plug::prelude::*;
use nih_plug_egui::EguiState;
use oversampling::Oversampler;
use curve_state::CurveState;
use shaper::{Mode, Shaper};
use std::sync::Arc;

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

/// Crossfade between the old and new curve table when an edit lands while audio is running.
const CROSSFADE_SECONDS: f32 = 0.005;

const DRY_LEN: usize = 64; // power of two > max latency
const _: () = assert!(oversampling::latency_samples(oversampling::MAX_STAGES) < DRY_LEN);

struct Channel {
    os: Oversampler,
    dry: [f32; DRY_LEN],
}

pub struct Waveshaper {
    params: Arc<WaveshaperParams>,
    shaper: Shaper,
    channels: Vec<Channel>,
    write: usize,
    stages: usize,
}

impl Default for Waveshaper {
    fn default() -> Self {
        let params = Arc::new(WaveshaperParams::default());
        let shaper = Shaper::new(params.curve.tables(), CROSSFADE_SECONDS * 44100.0);
        Self { params, shaper, channels: Vec::new(), write: 0, stages: 0 }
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
    const NAME: &'static str = "Distortion Wave";
    const VENDOR: &'static str = "Distortion Wave";
    const URL: &'static str = "https://github.com/nietzschean-can1ne/distortion-wave";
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
        buffer_config: &BufferConfig,
        context: &mut impl InitContext<Self>,
    ) -> bool {
        let n = audio_io_layout.main_input_channels.map_or(0, |c| c.get()) as usize;
        self.channels = (0..n).map(|_| Channel { os: Oversampler::new(), dry: [0.0; DRY_LEN] }).collect();
        // State restore may have replaced the curve; start from exactly what is published.
        self.shaper.set_fade_samples(CROSSFADE_SECONDS * buffer_config.sample_rate);
        self.shaper.snap();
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
        self.shaper.refresh();

        for mut frame in buffer.iter_samples() {
            let drive = util::db_to_gain(self.params.drive.smoothed.next());
            let out_gain = util::db_to_gain(self.params.output.smoothed.next());
            let mix = self.params.mix.smoothed.next();
            let w = self.write;
            let blend = self.shaper.advance();
            let shaper = &self.shaper;
            let shape = |v: f32| shaper.shape(mode, blend, v);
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
