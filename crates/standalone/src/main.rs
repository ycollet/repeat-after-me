use repeat_after_me::{Engine, LooperUi, MidiEvent, Shared, TRACKS};
use std::sync::atomic::Ordering;
use std::sync::Arc;

struct Notifications {
    shared: Arc<Shared>,
    sample_rate: jack::Frames,
}

impl jack::NotificationHandler for Notifications {
    unsafe fn shutdown(&mut self, _status: jack::ClientStatus, reason: &str) {
        self.shared.online.store(false, Ordering::Relaxed);
        eprintln!("JACK stopped: {reason}");
    }

    fn sample_rate(&mut self, _client: &jack::Client, sample_rate: jack::Frames) -> jack::Control {
        if sample_rate != self.sample_rate {
            self.shared
                .sample_rate_changed
                .store(true, Ordering::Relaxed);
            self.shared.online.store(false, Ordering::Relaxed);
            return jack::Control::Quit;
        }
        jack::Control::Continue
    }

    fn xrun(&mut self, _client: &jack::Client) -> jack::Control {
        self.shared.xruns.fetch_add(1, Ordering::Relaxed);
        jack::Control::Continue
    }
}

fn start_audio(
    shared: Arc<Shared>,
) -> Result<jack::AsyncClient<Notifications, impl jack::ProcessHandler>, Box<dyn std::error::Error>>
{
    let (client, _) = jack::Client::new("repeat_after_me", jack::ClientOptions::NO_START_SERVER)
        .map_err(|error| {
            format!("Cannot connect to JACK. Start your JACK server first: {error}")
        })?;
    let sample_rate = client.sample_rate();
    let mut engine = Engine::new(shared.clone(), sample_rate, 60)?;
    let master_l = client.register_port("master_in_L", jack::AudioIn::default())?;
    let master_r = client.register_port("master_in_R", jack::AudioIn::default())?;
    let mut tracks = Vec::with_capacity(TRACKS);
    for track in 1..=TRACKS {
        tracks.push([
            client.register_port(&format!("track_{track}_in_L"), jack::AudioIn::default())?,
            client.register_port(&format!("track_{track}_in_R"), jack::AudioIn::default())?,
        ]);
    }
    let midi = client.register_port("midi_in", jack::MidiIn::default())?;
    let mut out_l = client.register_port("out_L", jack::AudioOut::default())?;
    let mut out_r = client.register_port("out_R", jack::AudioOut::default())?;
    let audio_shared = shared.clone();
    let process = jack::contrib::ClosureProcessHandler::new(
        move |client: &jack::Client, scope: &jack::ProcessScope| {
            let left = out_l.as_mut_slice(scope);
            let right = out_r.as_mut_slice(scope);
            let playing = match client.transport().query_state() {
                Ok(state) => state == jack::TransportState::Rolling,
                Err(error) => {
                    left.fill(0.0);
                    right.fill(0.0);
                    audio_shared.online.store(false, Ordering::Relaxed);
                    eprintln!("Cannot read JACK transport: {error}");
                    return jack::Control::Quit;
                }
            };
            engine.begin_block(playing);
            let master = [master_l.as_slice(scope), master_r.as_slice(scope)];
            let inputs: [[&[f32]; 2]; TRACKS] = std::array::from_fn(|track| {
                [
                    tracks[track][0].as_slice(scope),
                    tracks[track][1].as_slice(scope),
                ]
            });
            let mut events = midi.iter(scope).peekable();
            for frame in 0..scope.n_frames() as usize {
                while events
                    .peek()
                    .is_some_and(|event| event.time as usize <= frame)
                {
                    if let Some(event) = events
                        .next()
                        .and_then(|event| MidiEvent::from_bytes(event.bytes))
                    {
                        engine.midi(event);
                    }
                }
                let output = engine.process_frame(
                    [master[0][frame], master[1][frame]],
                    std::array::from_fn(|track| [inputs[track][0][frame], inputs[track][1][frame]]),
                );
                left[frame] = output[0];
                right[frame] = output[1];
            }
            engine.publish();
            jack::Control::Continue
        },
    );
    let active = client.activate_async(
        Notifications {
            shared: shared.clone(),
            sample_rate,
        },
        process,
    )?;
    shared.online.store(true, Ordering::Relaxed);
    Ok(active)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|argument| argument == "--help" || argument == "-h") {
        println!("Repeat After Me\n\nStart JACK, then run repeat-after-me.\nConnect master_in_L/R, track_1_in_L/R through track_4_in_L/R,\nmidi_in, and out_L/R using your JACK connection manager.");
        return Ok(());
    }
    let shared = Arc::new(Shared::default());
    let active = start_audio(shared.clone())?;
    let ui_shared = shared.clone();
    let result = eframe::run_native(
        "Repeat After Me",
        eframe::NativeOptions {
            viewport: eframe::egui::ViewportBuilder::default().with_inner_size([900.0, 800.0]),
            ..Default::default()
        },
        Box::new(move |_| {
            Ok(Box::new(Application {
                ui: LooperUi::new(ui_shared),
            }))
        }),
    );
    shared.online.store(false, Ordering::Relaxed);
    active.deactivate()?;
    result.map_err(|error| format!("Cannot open the application window: {error}").into())
}

struct Application {
    ui: LooperUi,
}

impl eframe::App for Application {
    fn update(&mut self, ctx: &eframe::egui::Context, _frame: &mut eframe::Frame) {
        self.ui.show(ctx, "JACK audio and MIDI");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use repeat_after_me::{Action, Command, TrackSettings};
    use std::sync::atomic::{AtomicU32, AtomicUsize};
    use std::time::{Duration, Instant};

    fn wait_for(condition: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "JACK did not reach the expected state."
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    #[ignore = "requires an isolated JACK dummy server; see DOCUMENTATION.md"]
    fn jack_routes_audio_midi_and_transport() {
        assert!(
            std::env::var("JACK_DEFAULT_SERVER").is_ok_and(|name| name.starts_with("ramt_")),
            "Use a dedicated JACK server named ramt_<suffix>."
        );
        let shared = Arc::new(Shared::default());
        let looper = start_audio(shared.clone()).unwrap();
        let (driver, _) =
            jack::Client::new("looper_test_driver", jack::ClientOptions::NO_START_SERVER).unwrap();
        let mut source_l = driver
            .register_port("source_L", jack::AudioOut::default())
            .unwrap();
        let mut source_r = driver
            .register_port("source_R", jack::AudioOut::default())
            .unwrap();
        let sink_l = driver
            .register_port("sink_L", jack::AudioIn::default())
            .unwrap();
        let sink_r = driver
            .register_port("sink_R", jack::AudioIn::default())
            .unwrap();
        let mut midi = driver
            .register_port("midi", jack::MidiOut::default())
            .unwrap();
        let output = Arc::new([AtomicU32::new(0), AtomicU32::new(0)]);
        let captured = output.clone();
        let midi_request = Arc::new(AtomicUsize::new(0));
        let requests = midi_request.clone();
        let midi_errors = Arc::new(AtomicUsize::new(0));
        let errors = midi_errors.clone();
        let driver = driver
            .activate_async(
                (),
                jack::contrib::ClosureProcessHandler::new(
                    move |_: &jack::Client, scope: &jack::ProcessScope| {
                        source_l.as_mut_slice(scope).fill(0.125);
                        source_r.as_mut_slice(scope).fill(-0.25);
                        captured[0].store(sink_l.as_slice(scope)[0].to_bits(), Ordering::Relaxed);
                        captured[1].store(sink_r.as_slice(scope)[0].to_bits(), Ordering::Relaxed);
                        let mut writer = midi.writer(scope);
                        let request = requests.swap(0, Ordering::Relaxed);
                        if request != 0 {
                            let bytes = [if request == 1 { 0x90 } else { 0x80 }, 60, 127];
                            if writer
                                .write(&jack::RawMidi {
                                    time: 0,
                                    bytes: &bytes,
                                })
                                .is_err()
                            {
                                errors.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        jack::Control::Continue
                    },
                ),
            )
            .unwrap();
        let client = driver.as_client();
        for (from, to) in [
            ("source_L", "master_in_L"),
            ("source_R", "master_in_R"),
            ("source_R", "track_2_in_L"),
            ("source_L", "track_2_in_R"),
            ("midi", "midi_in"),
        ] {
            client
                .connect_ports_by_name(
                    &format!("looper_test_driver:{from}"),
                    &format!("repeat_after_me:{to}"),
                )
                .unwrap();
        }
        for channel in ["L", "R"] {
            client
                .connect_ports_by_name(
                    &format!("repeat_after_me:out_{channel}"),
                    &format!("looper_test_driver:sink_{channel}"),
                )
                .unwrap();
        }
        shared
            .send(Command::Configure(
                1,
                TrackSettings {
                    master: false,
                    ..TrackSettings::default()
                },
            ))
            .unwrap();
        for track in 0..2 {
            shared
                .send(Command::Trigger(track, Action::Record))
                .unwrap();
        }
        wait_for(|| shared.tracks[1].armed.load(Ordering::Relaxed));
        client.transport().start().unwrap();
        wait_for(|| shared.tracks[1].length.load(Ordering::Relaxed) > 1024);
        client.transport().stop().unwrap();
        wait_for(|| shared.tracks[1].state.load(Ordering::Relaxed) == 1);
        client.transport().start().unwrap();
        let captured_output = || {
            output
                .each_ref()
                .map(|sample| f32::from_bits(sample.load(Ordering::Relaxed)))
        };
        wait_for(|| captured_output() == [-0.125, -0.125]);
        shared
            .send(Command::Learn(Some((0, Action::Stop))))
            .unwrap();
        wait_for(|| shared.learning.load(Ordering::Relaxed) == 1);
        midi_request.store(1, Ordering::Relaxed);
        wait_for(|| shared.binding_label(0, Action::Stop) == "Ch 1 Note 60");
        midi_request.store(2, Ordering::Relaxed);
        wait_for(|| midi_request.load(Ordering::Relaxed) == 0);
        midi_request.store(1, Ordering::Relaxed);
        wait_for(|| shared.tracks[0].state.load(Ordering::Relaxed) == 1);
        wait_for(|| captured_output() == [-0.25, 0.125]);
        assert_eq!(midi_errors.load(Ordering::Relaxed), 0);
        client.transport().stop().unwrap();
        driver.deactivate().unwrap();
        looper.deactivate().unwrap();
    }
}
