# Distortion Wave

A Fruity-WaveShaper-style distortion plugin (VST3 + CLAP) built with [nih-plug](https://github.com/robbert-vdh/nih-plug). The centerpiece is a user-drawable transfer curve mapping input sample value to output sample value.

## Features
- Drawing tools (egui tool selector: **Points / Pencil / Line**). The 4096-entry lookup table is the source of truth; tools write into it. Pencil: drag to draw freehand (linear interpolation between mouse samples, last write wins when a stroke doubles back). Line: press, drag, release to write a straight segment (Shift snaps to horizontal / vertical / 45 degrees). In Symmetric mode a stroke on either half is mirrored onto the positive half. A **Smooth** slider (default 0.5, gaussian sigma 48 bins) is applied live while drawing, and a **Smooth** button runs one pass over the whole curve. Going back to Points after drawing asks you to **Refit** (approximate the drawing with up to 64 points, lossy) or **Revert** (restore the last point set). A drawn curve persists as a 512-entry table (cubic-interpolated back to 4096); a point curve persists as points only. Table updates reach the audio thread through a lock-free seqlock and are crossfaded over 5 ms.
- Points tool: drag points, click empty space to add one, right-click or double-click a point to remove it. Identity diagonal shown for reference. Presets: identity, soft clip, hard clip, asymmetric/tube, staircase.
- Curve interpolation: monotone cubic Hermite (Fritsch-Carlson). Unlike Catmull-Rom it never overshoots between points and keeps flat segments exactly flat, so a hard-clip curve really clamps. Evaluated into a 4096-entry lookup table (linear interpolation at audio rate) whenever the points change, on the GUI/state thread - never per sample.
- `Symmetric` mode mirrors the positive half onto the negative half (odd symmetry); `Free` uses the curve as drawn. Output is hard-clamped to [-1, 1] after shaping.
- Oversampling 1x/2x/4x/8x (cascaded polyphase linear-phase FIR half-band stages). Latency (0 / 24 / 36 / 42 samples) is reported to the host; the dry path is delayed to match.
- Parameters: Drive (-12..+36 dB), Output (dB), Dry/Wet (%), Mode, Oversampling. Smoothed where it matters.
- The curve (points, plus a 512-entry table when drawn) persists in plugin state; sessions saved by earlier builds still load.

## Oversampling and measured aliasing
Oversampling is 1x/2x/4x/8x. Figures below come from `tests/dsp.rs` (`cargo test --release --test dsp -- --nocapture`). They measure the power in FFT bins that are not harmonics of the input, relative to the fundamental. Input is a 0.95-amplitude sine at about 5.9 kHz (bin 2000 of 16384, as if at 48 kHz). Odd harmonics from that fold to distinct non-harmonic bins, so any energy there is aliasing.

Hard-clip preset, alias / fundamental:

| Oversampling | 1x | 2x | 4x | 8x |
|---|---|---|---|---|
| dB | -26.4 | -38.3 | -51.2 | -62.9 |

Freehand (Pencil) stroke with about 5 px of simulated hand jitter, non-harmonic energy / fundamental:

| Oversampling | Raw (Smooth 0) | Smooth 0.5 (default) | Soft-clip preset, for reference |
|---|---|---|---|
| 4x | -42.6 dB | -52.6 dB | -73.2 dB |
| 8x | -45.4 dB | -66.6 dB | -73.6 dB |

These are single test signals, not a general guarantee. A jagged drawn curve aliases more than a smooth one, which is what the Smooth control is for.

## Downloads
Tagged releases (`v*`) are built by GitHub Actions for Windows x86_64 and attached to the repository's Releases page as a zip (VST3 + CLAP, `LICENSE`, `README.md`) with a `.sha256` file.

### macOS / Logic Pro (Audio Unit)
Releases also include `distortion_wave-<version>-macos-arm64.zip` (Apple Silicon): `Distortion Wave.component` (AUv2), plus `distortion_wave.vst3` and `distortion_wave.clap`.

```
cp -R "Distortion Wave.component" ~/Library/Audio/Plug-Ins/Components/
# VST3: ~/Library/Audio/Plug-Ins/VST3/   CLAP: ~/Library/Audio/Plug-Ins/CLAP/
xattr -cr ~/Library/Audio/Plug-Ins/Components/"Distortion Wave.component"   # clear the download quarantine flag
```
The binaries are ad-hoc signed, not Developer ID signed or notarised, so Gatekeeper may block them until the quarantine flag is cleared as above. The `.component` embeds the CLAP; it does not need the separate `.clap`.

Status: the AU passes `auval -v aufx DsWv Dwav` on a GitHub `macos-latest` runner in CI. It has not been tested inside Logic Pro on a real Mac. AU codes: type `aufx`, subtype `DsWv`, manufacturer `Dwav`. The AUv2 wrapper is built with [free-audio/clap-wrapper](https://github.com/free-audio/clap-wrapper) (pinned to v0.18.0, see `packaging/macos-au/`).

## Build
```
cargo xtask bundle distortion_wave --release   # -> target/bundled/distortion_wave.vst3 (+ .clap)
cargo test --release
```
Install on Windows: copy `distortion_wave.vst3` to `C:\Program Files\Common Files\VST3\` (needs admin), then rescan plug-ins in your host.

## License
GPL-3.0-or-later; full text in [`LICENSE`](LICENSE).

The reason is the VST3 export, not a preference. nih-plug is ISC-licensed, but its VST3 wrapper links the `vst3-sys` bindings to Steinberg's VST3 SDK, and those bindings are GPLv3. A distributed VST3 binary built from this code is therefore a GPLv3 work, and anyone who distributes it must offer the corresponding source under the same terms.

If you reuse the DSP (`src/shaper.rs`, `src/oversampling.rs`, `src/draw.rs`) in your own project, you are bound by GPLv3 as soon as you copy this code, whatever plugin format you ship. The `vst3-sys` requirement is a separate constraint that applies to any VST3 build, including one made from your own code. The CLAP export does not link those bindings, but this repository's code is GPLv3 either way. Ableton Live does not load CLAP, so the VST3 is the one that matters here.

## Verified in Ableton Live 12.3.6 (Windows)
Screenshots in `docs/live-verification/`: plugin listed under Plug-Ins (vendor "Waveshaper"), loads on an audio track and after an Operator on a MIDI track, editor renders (diagonal, points, presets, sliders, mode/oversampling), point drag and presets change the curve, hard-clip + 24 dB drive visibly clips and a Spectrum device shows the harmonic series, Drive/Output/Dry-Wet/Mode/Oversampling appear in Live's automation chooser, and the staircase curve + parameters survive save/close/reopen of the set. A ~4 minute stress run (continuous point drags plus 1x/2x/4x/8x switching during playback, release build) caused no crash and no logged errors; audible glitches could not be judged by the automated driver.
