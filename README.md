# Repeat After Me

A four-track stereo audio looper, written in Rust with an egui interface.
Use JACK audio and MIDI in standalone mode.
Save standalone sessions through RaySession or another NSM-compatible manager.
Use your host's audio, MIDI, and transport with the VST3 or CLAP plugin.

## Installation

Install Rust and JACK development files.
On macOS, use `brew install rust jack pkg-config`.
See [platform requirements](DOCUMENTATION.md#requirements) for Linux packages.

## Quick start

Start your JACK server, then run:

```sh
cargo run --release -p repeat-after-me-standalone
```

Connect JACK inputs and outputs using your connection manager.
Press **Record**, then **Start**, to record track 1.
Press **Record** again to finish recording and loop playback.
The maximum recording duration defaults to 60 seconds.

Build both plugin formats:

```sh
cargo xtask bundle repeat-after-me-plugin --release
```

Find plugin bundles in `target/bundled/`.
See [DOCUMENTATION.md](DOCUMENTATION.md) for routing, shortcuts, MIDI learning, and recording controls.
