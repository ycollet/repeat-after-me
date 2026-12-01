# Repeat After Me documentation

## Requirements

Use a current stable Rust toolchain.
The first build downloads dependencies from crates.io and GitHub.
The plugin framework uses a pinned NIH-plug revision.

Install JACK and its development files for the standalone application.
For example, install these packages on macOS:

```sh
brew install rust jack pkg-config
```

On Debian or Ubuntu, install the audio and windowing development packages:

```sh
sudo apt install build-essential pkg-config jackd2 libjack-jackd2-dev \
  libasound2-dev libgl1-mesa-dev libx11-dev libxcursor-dev libxi-dev \
  libxrandr-dev libxinerama-dev libxkbcommon-dev libwayland-dev
```

Install Rust separately using [rustup](https://rustup.rs/).
For example, run `rustup update stable` after installation.

Plugin-only builds do not require JACK.
For example, `cargo build -p repeat-after-me-plugin --release` builds the plugin library without the standalone application.

## Standalone routing

Start JACK before launching the application.
For example, start JACK through QjackCtl, then run:

```sh
cargo run --release -p repeat-after-me-standalone
```

The application registers these ports under `repeat_after_me`:

| Port | Purpose |
| --- | --- |
| `master_in_L`, `master_in_R` | Shared stereo recording source |
| `track_1_in_L`, `track_1_in_R` | Track 1's separate stereo source |
| `track_2_in_L`, `track_2_in_R` | Track 2's separate stereo source |
| `track_3_in_L`, `track_3_in_R` | Track 3's separate stereo source |
| `track_4_in_L`, `track_4_in_R` | Track 4's separate stereo source |
| `midi_in` | Notes and control change messages |
| `out_L`, `out_R` | Mixed loop playback |

Use a JACK connection manager to route ports.
For example, connect your interface's capture pair to `master_in_L` and `master_in_R`.
Connect `out_L` and `out_R` to the interface's playback pair.
Connect your MIDI controller's output to `midi_in`.

The application does not connect physical ports automatically.
For example, route a second instrument to track 2's separate inputs without changing the master source.

## Recording and playback

- Select **Master** to record the shared stereo input.
- Clear **Master** to record the track's separate stereo input.
- Press **Record** to arm a track.
- Press **Start** to begin the armed recording.
- Press **Record** or **Start** again to finish recording and begin looping.
- Press **Stop** to finish recording without playback, or stop an existing loop.
- Press **Start** on a stopped loop to replay it from the beginning.
- Press **Clear** to remove a track's recording and disarm it.

For example, press **Record**, **Start**, play a phrase, then press **Record** to repeat the phrase.

Recording replaces the selected track's previous loop.
For example, arm an existing loop and press **Start** to replace it rather than overdub.
Arming alone does not interrupt an existing loop.
For example, press **Record** during playback, then choose when to press **Start**.

Loops have independent lengths.
For example, record two seconds on track 1 and three seconds on track 2.
Tracks mix at their original levels without normalization or limiting.
For example, reduce source levels when recording several loud instruments.

The output contains recorded loops only.
For example, enable direct monitoring in your interface or host to hear an instrument during recording.
This avoids an automatic input-to-output path that could create feedback.

## Threshold recording

The **Thresh** checkbox delays an armed recording until the selected input reaches the **Level** value.
The input envelope follows stereo peaks with immediate attack and a ten-millisecond release.
The slider uses decibels relative to full scale, abbreviated dBFS.

- Enable **Thresh**.
- Set **Level**, for example, to `-24 dBFS`.
- Press **Record**, then **Start**.
- Play an instrument above the selected level.

The recording includes the sample that reaches the threshold.
For example, silence before a loud drum hit does not consume recording space.
Press **Stop** to cancel waiting without replacing the previous loop.

## Recording duration and waveform

The **Maximum recording duration** field starts at 60 seconds.
The field accepts whole seconds from 1 through 600, subject to a 512 MiB recording memory limit.
For example, enter `120` and press **Apply duration (clears all tracks)** for two-minute recordings.
Applying a duration removes all recorded loops and stops every track.
The active limit changes when the audio callback receives the prepared buffers.

Memory use depends on the sample rate.
For example, four 60-second stereo buffers require approximately 88 MiB at 48,000 samples per second.
Resizing temporarily retains both buffer sets until the interface reclaims the old buffers.
For example, replacing 60-second buffers with 120-second buffers temporarily uses approximately 264 MiB at that sample rate.

Reaching the limit finishes recording and starts loop playback automatically.
For example, a 60-second recording starts repeating when it reaches 60 seconds.
Each track displays a peak waveform and a playback position marker.
For example, a drum recording displays taller peaks at louder hits.

## Keyboard shortcuts

Shortcuts work while the application or plugin editor has keyboard focus.
Typing in an editable field does not trigger track actions.
For example, editing the duration does not start a recording.

| Track | Start | Stop | Record |
| --- | --- | --- | --- |
| 1 | Q | W | E |
| 2 | A | S | D |
| 3 | Z | X | C |
| 4 | V | B | N |

For example, press **E**, then **Q**, to start recording track 1.
In plugin mode, configure your host to forward keyboard input to the editor.
For example, enable the host's plugin keyboard-focus option when shortcuts do not arrive.

## MIDI learning

Musical Instrument Digital Interface, abbreviated MIDI, carries controller and note events.
Each action can learn one note or one control change message.
Bindings distinguish channels and event types.
For example, note 60 on channel 1 differs from note 60 on channel 2.

- Click **Learn** beside the desired track action.
- Press a controller pad, note, or momentary control button.
- Hover over **Learn** to inspect the binding.
- Click **Cancel learn** to cancel a pending assignment.
- Right-click **Learn** to remove its binding.

For example, learn note 60 for track 1's **Record** action.
The learning event only assigns the binding; it does not trigger the action.
Release the note, then press it again to arm recording.
Learn a second note for **Start** to begin recording.

Control change messages, abbreviated CC, trigger when their value changes from zero to a positive value.
For example, a sustain pedal sending CC 64 with values 127 and 0 works as a momentary button.
Repeated positive values do not retrigger the action.
For example, moving a controller from 64 to 100 does not toggle recording again.
Learning an existing binding moves it to the newly selected action.

## Transport

JACK transport starts and stops all tracks in standalone mode.
Plugin mode follows the host's transport instead.
For example, arm two tracks, then start JACK transport to record both.

Transport start restarts existing loops from their beginnings.
Transport stop finalizes active recordings, stops loops, and disarms tracks.
For example, stop the host after recording a phrase, then restart it to hear the loop.
Local controls remain available while transport runs or remains stopped.
For example, stop one track while the other tracks continue.

Transport changes apply at audio block boundaries.
Incoming MIDI actions apply at their sample offsets within each block.
For example, a MIDI start event halfway through a block begins recording at that point.
There is no tempo quantization or time stretching.
For example, changing host tempo does not change an existing loop's duration.

## Building and installing plugins

Build both Virtual Studio Technology 3, abbreviated VST3, and CLever Audio Plug-in, abbreviated CLAP, bundles:

```sh
cargo xtask bundle repeat-after-me-plugin --release
```

The command places `Repeat After Me.vst3` and `Repeat After Me.clap` inside `target/bundled/`.
For example, copy these bundles into your user plugin directories:

| Platform | VST3 directory | CLAP directory |
| --- | --- | --- |
| macOS | `~/Library/Audio/Plug-Ins/VST3/` | `~/Library/Audio/Plug-Ins/CLAP/` |
| Linux | `~/.vst3/` | `~/.clap/` |
| Windows | `%LOCALAPPDATA%\Programs\Common\VST3\` | `%LOCALAPPDATA%\Programs\Common\CLAP\` |

Configure custom search paths when your host does not scan these directories.
For example, add `~/.clap/` to the host's CLAP search paths.
Build for the host's processor architecture.
For example, use an Apple Silicon build with a native Apple Silicon host.

The plugin uses host audio and MIDI rather than opening a JACK client.
Its main stereo input supplies **Master**.
Four stereo auxiliary inputs supply the separate track sources.
For example, route an instrument bus into **Track 3** and clear track 3's **Master** checkbox.
The main stereo output carries the mixed loops.
Enable all auxiliary input buses when your host requires explicit bus activation.
For example, enable **Track 1** through **Track 4** in the host's routing panel.

Your host must support four stereo auxiliary inputs to expose every separate source.
For example, use the shared master input when your host cannot route multiple auxiliary buses.

## Session lifetime and errors

Recordings, routing selections, duration changes, and learned bindings remain in memory for the current application or plugin instance.
They are not saved to disk or restored with host projects.
For example, export loop audio through your host before closing an instance.
The plugin saves its editor window state only.
For example, reopening its editor preserves the window state without exporting recorded audio.

Changing the plugin sample rate clears recordings because their timing depends on the sample rate.
For example, changing a project from 44,100 to 48,000 samples per second creates empty recording buffers.
Restart the standalone application after changing JACK's sample rate.
For example, close the application, change JACK settings, and launch the application again.

The interface reports inactive audio, rejected duration changes, full control queues, and JACK underruns.
For example, increase JACK's buffer size if the underrun counter grows.
JACK connection and plugin initialization failures also report their causes.
For example, start the JACK server when launch reports that it cannot connect.

## Development

The workspace shares one recording engine and one egui interface between both frontends.
For example, changing threshold logic in `crates/looper` affects standalone and plugin modes.

- `crates/looper`: recording engine, controls, waveforms, and unit tests.
- `crates/standalone`: JACK ports, MIDI input, transport, and application window.
- `crates/plugin`: host audio routing, MIDI events, and VST3/CLAP exports.
- `xtask`: platform-specific plugin bundles.

Run the development checks:

```sh
cargo fmt --all -- --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The JACK integration test requires an isolated dummy server.
For example, start this server in a separate terminal:

```sh
jackd --no-realtime --name ramt_local -d dummy
```

Run the integration test against that server:

```sh
JACK_DEFAULT_SERVER=ramt_local \
  cargo test -p repeat-after-me-standalone -- --ignored
```

Stop the dummy server after the test.
The test checks stereo routing, separate track inputs, MIDI learning, and transport control.
