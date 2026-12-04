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
Transport does not supply the shared matching tempo.
For example, changing host tempo does not change the application's **Shared tempo** value.

## Automatic tempo matching

Each track has an optional **Match tempo** checkbox, disabled by default.
The application analyzes completed recordings for a regular beat.
The first reliable detection sets **Shared tempo**, even when that track's checkbox remains disabled.
For example, recording a steady drum phrase at 120 beats per minute sets the shared tempo near 120.

- Record your reference phrase and finish the recording.
- Enable **Match tempo** on another track.
- Record a rhythmic phrase on that track.
- Adjust **Shared tempo** to change the tempo of all enabled tracks.

For example, a phrase recorded at 90 beats per minute can follow a shared tempo of 120.
The application stretches enabled loops without changing their musical pitch.
For example, a recorded A note stays an A when the loop becomes shorter.
Tracks without **Match tempo** retain their original timing.
For example, leave a sustained drone unchecked while adjusting a drum loop.

Tempo analysis and stretching run outside the audio callback.
Existing audio continues playing until the adjusted version becomes available.
For example, a long loop can continue at its previous tempo while the interface displays **Analyzing / adjusting tempo...**.
Changing the shared tempo rebuilds enabled loops from their original recordings.
For example, repeatedly changing between 100 and 120 does not repeatedly stretch an already processed copy.
Disabling **Match tempo** returns to the original recording.
For example, uncheck it to hear the phrase at its recorded speed.

The interface shows each detected tempo and reports uncertain analysis.
Detection works best with several clear, evenly spaced beats.
For example, record at least four seconds of steady percussion before finishing the take.
Silence, sustained notes, irregular rhythms, and very short phrases might not produce a reliable tempo.
For example, an unrecognized phrase keeps playing unchanged and displays **No reliable beat detected**.
Detection can confuse a beat with its double or half tempo.
For example, check the displayed value before using a complex rhythm as your reference.

Shared tempo accepts 40 through 240 beats per minute.
The adjusted loop must fit within the active maximum recording duration.
For example, slowing an eight-second loop to sixteen seconds requires a recording limit of at least sixteen seconds.
Changing the recording limit still clears all tracks.
For example, choose a sufficient limit before recording.
Large tempo changes can introduce audible stretching artifacts.
For example, prefer small corrections when preserving drum attacks matters.
Processing needs additional memory for copied and adjusted audio.
For example, four adjusted 60-second loops can use another 88 MiB at 48,000 samples per second.

Matching changes tempo, not beat alignment or recording boundaries.
For example, record complete beats to avoid an uneven repeat at the loop boundary.
Changing shared tempo preserves each playing loop's relative position rather than restarting all tracks.
For example, adjusting the tempo halfway through a loop keeps playback near its midpoint.

Host projects and NSM sessions preserve shared tempo, track checkboxes, and original recordings.
For example, reopening a project rebuilds adjusted versions in the background without altering saved source audio.
Older saved sessions still open with tempo matching disabled.
For example, a project saved before this feature plays its loops at their original speeds.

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

## Plugin state

Both plugin formats save complete recordings and controls inside the host's project or plugin preset.
Saved controls include input selections, thresholds, MIDI bindings, recording duration, shared tempo, tempo matching, and editor window size.
For example, save your host project, close it, and reopen it to recover all four loops.
No external audio files or NSM manager are required.
For example, moving the project also moves the plugin's recorded audio.

Saving works while playback runs or the host suspends audio processing.
Saving during recording captures the completed audio available at the snapshot boundary.
For example, saving midway through a take preserves its recorded beginning without stopping the take.
Long recordings increase project size and temporarily require additional memory while saving.
For example, four full 60-second loops contain approximately 88 MiB before host-state encoding at 48,000 samples per second.

Restored loops start stopped and disarmed.
A running host transport starts them when processing resumes.
For example, press the host's play button after reopening a stopped project.
The interface refreshes its controls and waveforms after loading another preset.
For example, loading a preset restores its threshold sliders while the editor remains open.

The plugin adjusts recorded samples when the host sample rate changes.
It preserves loop duration using interpolation between neighboring samples.
For example, reopening a 44,100-sample-per-second project at 48,000 samples per second retains loop timing.
An unsupported duration or insufficient memory rejects restoration with an error.
For example, reduce the host sample rate when the recording limit would exceed available storage.

Older projects contain editor settings only.
They reopen with empty tracks and default controls.
For example, loading an older preset does not retain loops from the previously loaded preset.
Invalid saved audio reports an error instead of replacing existing recordings.
For example, restore the previous project backup after a corrupted-state error.

## RaySession and NSM sessions

The standalone application supports the Non Session Manager protocol, abbreviated NSM.
For example, RaySession can launch it and save its recorded loops.

Install the standalone executable:

```sh
cargo install --locked --path crates/standalone
```

- Start JACK before opening your RaySession project.
- Add `repeat-after-me` as an NSM application in RaySession.
- Select its full executable path if RaySession cannot find it.
- Connect audio and MIDI ports through RaySession's patchbay.
- Record your loops, finish recording, and save the RaySession project.
- Close and reopen the project to restore the saved loops.

For example, select `/home/you/.cargo/bin/repeat-after-me` as the executable.
RaySession supplies `NSM_URL` automatically.
For example, launch the application through RaySession rather than setting this variable yourself.

The application waits for NSM's open request before creating its JACK client.
It uses the client identifier supplied by the manager.
For example, an instance can appear as `repeat_after_me.nABCD` in the patchbay.
It still makes no automatic audio or MIDI connections.
For example, let RaySession remember the connections between the looper and your interface.

Session saves include all recordings, source selections, thresholds, MIDI bindings, recording duration, shared tempo, and tempo matching.
For example, restoring a session also restores track 2's separate input selection and learned recording button.
Restored tracks start stopped and disarmed.
For example, press **Start** to replay a restored loop.
An already-running JACK transport starts restored loops when processing begins.

The application stores `session.ram` inside the directory assigned by NSM.
For example, `repeat_after_me.nABCD/session.ram` contains one instance's complete session.
The file includes its format version and original sample rate.
For example, a session recorded at 48,000 samples per second requires JACK to use that rate when reopening.
The application reports mismatches rather than changing the recording's speed.

Saving copies audio in bounded portions while existing loops continue playing.
For example, save a finished performance without stopping loop playback.
The snapshot temporarily needs another set of recording buffers.
For example, 60-second buffers need approximately 88 MiB of additional memory at 48,000 samples per second.

The manager receives an error if recording is active or session content changes during the snapshot.
For example, finish a take before saving the RaySession project.
Failed saves keep the previous session file intact.
For example, a disk-full error does not replace a previously saved session.

The application reports unsaved changes to the manager.
For example, learning a MIDI binding marks the session as changed.
The interface shows the manager name, session name, and save status.
For example, it displays **Saving...** while the background worker writes the session.

Live session switching and optional window hiding are not advertised.
For example, the manager restarts the application when switching sessions.
Closing the application window exits the client.
For example, save the RaySession project before closing that window.
Termination signals close the client without displaying a save dialog.
For example, RaySession can stop the client immediately after completing a save.

An invalid or unreachable `NSM_URL` produces a startup warning and disables session management.
For example, remove an obsolete `NSM_URL` when launching outside RaySession.

## Session lifetime and errors

Unmanaged standalone instances keep recordings and controls in memory only.
For example, use RaySession when you need to restore a standalone session.

Restart the standalone application after changing JACK's sample rate.
For example, close the application, change JACK settings, and launch the application again.

The interface reports inactive audio, rejected duration changes, full control queues, and JACK underruns.
For example, increase JACK's buffer size if the underrun counter grows.
JACK connection and plugin initialization failures also report their causes.
For example, start the JACK server when launch reports that it cannot connect.

## Development

The workspace shares one recording engine and one egui interface between both frontends.
For example, changing threshold logic in `crates/looper` affects standalone and plugin modes.

- `crates/looper`: recording engine, controls, waveforms, and versioned session data.
- `crates/standalone`: JACK ports, MIDI input, NSM lifecycle, session files, and application window.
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
The test checks stereo routing, separate inputs, MIDI learning, transport, managed client names, and session restoration.
Protocol tests use a local mock manager without requiring JACK.
For example, `cargo test -p repeat-after-me-standalone` checks announcement, save replies, dirty notifications, and save errors.
