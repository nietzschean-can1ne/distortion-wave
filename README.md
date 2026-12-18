# Waveshaper

A Fruity-WaveShaper-style distortion plugin (VST3 + CLAP) built with [nih-plug](https://github.com/robbert-vdh/nih-plug). The centerpiece is a user-drawable transfer curve mapping input sample value to output sample value.

## Features
- Curve editor (egui): drag points, click empty space to add one, right-click or double-click a point to remove it. Identity diagonal shown for reference. Presets: identity, soft clip, hard clip, asymmetric/tube, staircase.
- Curve interpolation: monotone cubic Hermite (Fritsch-Carlson). Unlike Catmull-Rom it never overshoots between points and keeps flat segments exactly flat, so a hard-clip curve really clamps. Evaluated into a 4096-entry lookup table (linear interpolation at audio rate) whenever the points change, on the GUI/state thread - never per sample.
- `Symmetric` mode mirrors the positive half onto the negative half (odd symmetry); `Free` uses the curve as drawn. Output is hard-clamped to [-1, 1] after shaping.
- Oversampling 1x/2x/4x/8x (cascaded polyphase linear-phase FIR half-band stages). Latency (0 / 24 / 36 / 42 samples) is reported to the host; the dry path is delayed to match.
- Parameters: Drive (-12..+36 dB), Output (dB), Dry/Wet (%), Mode, Oversampling. Smoothed where it matters.
- Curve points persist in plugin state.

## Build
```
cargo xtask bundle waveshaper --release   # -> target/bundled/waveshaper.vst3 (+ .clap)
cargo test --release
```
Copy `waveshaper.vst3` to `C:\Program Files\Common Files\VST3\` (needs admin).

## Licensing
VST3 export links the `vst3-sys` bindings, which are GPLv3, so **the VST3 binary is GPLv3** (this crate is GPL-3.0-or-later). The CLAP export nih-plug also produces is not encumbered that way. Ableton doesn't load CLAP today, but the export comes for free.
