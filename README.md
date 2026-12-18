# nietzschean_can1ne Distortion Wave

A Fruity-WaveShaper-style distortion plugin (VST3 + CLAP) built with [nih-plug](https://github.com/robbert-vdh/nih-plug). The centerpiece is a user-drawable transfer curve mapping input sample value to output sample value.

## Features
- Drawing tools (egui tool selector: **Points / Pencil / Line**). The 4096-entry lookup table is the source of truth; tools write into it. Pencil: drag to draw freehand (linear interpolation between mouse samples, last write wins when a stroke doubles back). Line: press, drag, release to write a straight segment (Shift snaps to horizontal / vertical / 45 degrees). In Symmetric mode a stroke on either half is mirrored onto the positive half. A **Smooth** slider (default 0.5, gaussian sigma 48 bins) is applied live while drawing, and a **Smooth** button runs one pass over the whole curve. Going back to Points after drawing asks you to **Refit** (approximate the drawing with up to 64 points, lossy) or **Revert** (restore the last point set). A drawn curve persists as a 512-entry table (cubic-interpolated back to 4096); a point curve persists as points only. Table updates reach the audio thread through a lock-free seqlock and are crossfaded over 5 ms.
- Points tool: drag points, click empty space to add one, right-click or double-click a point to remove it. Identity diagonal shown for reference. Presets: identity, soft clip, hard clip, asymmetric/tube, staircase.
- Curve interpolation: monotone cubic Hermite (Fritsch-Carlson). Unlike Catmull-Rom it never overshoots between points and keeps flat segments exactly flat, so a hard-clip curve really clamps. Evaluated into a 4096-entry lookup table (linear interpolation at audio rate) whenever the points change, on the GUI/state thread - never per sample.
- `Symmetric` mode mirrors the positive half onto the negative half (odd symmetry); `Free` uses the curve as drawn. Output is hard-clamped to [-1, 1] after shaping.
- Oversampling 1x/2x/4x/8x (cascaded polyphase linear-phase FIR half-band stages). Latency (0 / 24 / 36 / 42 samples) is reported to the host; the dry path is delayed to match.
- Parameters: Drive (-12..+36 dB), Output (dB), Dry/Wet (%), Mode, Oversampling. Smoothed where it matters.
- The curve (points, plus a 512-entry table when drawn) persists in plugin state; sessions saved by earlier builds still load.

## Build
```
cargo xtask bundle nietzschean_can1ne_distortion_wave --release   # -> target/bundled/nietzschean_can1ne_distortion_wave.vst3 (+ .clap)
cargo test --release
```
Copy `nietzschean_can1ne_distortion_wave.vst3` to `C:\Program Files\Common Files\VST3\` (needs admin).

## Licensing
VST3 export links the `vst3-sys` bindings, which are GPLv3, so **the VST3 binary is GPLv3** (this crate is GPL-3.0-or-later). The CLAP export nih-plug also produces is not encumbered that way. Ableton doesn't load CLAP today, but the export comes for free.

## Verified in Ableton Live 12.3.6 (Windows)
Screenshots in `docs/live-verification/`: plugin listed under Plug-Ins (vendor "Waveshaper"), loads on an audio track and after an Operator on a MIDI track, editor renders (diagonal, points, presets, sliders, mode/oversampling), point drag and presets change the curve, hard-clip + 24 dB drive visibly clips and a Spectrum device shows the harmonic series, Drive/Output/Dry-Wet/Mode/Oversampling appear in Live's automation chooser, and the staircase curve + parameters survive save/close/reopen of the set. A ~4 minute stress run (continuous point drags plus 1x/2x/4x/8x switching during playback, release build) caused no crash and no logged errors; audible glitches could not be judged by the automated driver.
