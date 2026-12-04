use crate::engine::{Action, Command, Shared, TrackSettings, TRACKS, WAVE_BINS};
use egui::{Color32, Key, Stroke};
use std::array;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

const KEYS: [[Key; 3]; TRACKS] = [
    [Key::Q, Key::W, Key::E],
    [Key::A, Key::S, Key::D],
    [Key::Z, Key::X, Key::C],
    [Key::V, Key::B, Key::N],
];
const KEY_LABELS: [[&str; 3]; TRACKS] = [
    ["Q", "W", "E"],
    ["A", "S", "D"],
    ["Z", "X", "C"],
    ["V", "B", "N"],
];

pub struct LooperUi {
    shared: Arc<Shared>,
    settings: [TrackSettings; TRACKS],
    seconds: u32,
    error: Option<String>,
    state_generation: u64,
}

impl LooperUi {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self {
            settings: array::from_fn(|index| {
                let view = &shared.tracks[index];
                TrackSettings {
                    master: view.master.load(Ordering::Relaxed),
                    threshold: view.threshold.load(Ordering::Relaxed),
                    level_db: view.level_db.load(),
                    tempo_sync: view.tempo_sync.load(Ordering::Relaxed),
                }
            }),
            seconds: shared.seconds.load(Ordering::Relaxed),
            state_generation: shared.state_generation.load(Ordering::Acquire),
            shared,
            error: None,
        }
    }

    fn send(&mut self, command: Command) {
        if let Err(error) = self.shared.send(command) {
            self.error = Some(error.into());
        }
    }

    pub fn report_error(&mut self, error: impl Into<String>) {
        self.error = Some(error.into());
    }

    pub fn show(&mut self, ctx: &egui::Context, backend: &str) {
        let generation = self.shared.state_generation.load(Ordering::Acquire);
        if generation != self.state_generation {
            self.settings = array::from_fn(|index| {
                let view = &self.shared.tracks[index];
                TrackSettings {
                    master: view.master.load(Ordering::Relaxed),
                    threshold: view.threshold.load(Ordering::Relaxed),
                    level_db: view.level_db.load(),
                    tempo_sync: view.tempo_sync.load(Ordering::Relaxed),
                }
            });
            self.seconds = self.shared.seconds.load(Ordering::Relaxed);
            self.state_generation = generation;
        }
        while let Some(error) = self.shared.take_error() {
            self.error = Some(error);
        }
        self.shared.collect_retired();
        if self.shared.resize_rejected.swap(false, Ordering::Relaxed) {
            self.error =
                Some("The sample rate changed during resizing. Apply the duration again.".into());
        }
        ctx.request_repaint_after(Duration::from_millis(33));
        if !ctx.wants_keyboard_input() {
            let events = ctx.input(|input| input.events.clone());
            for event in events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } = event
                {
                    if modifiers.is_none() {
                        for (track, keys) in KEYS.iter().enumerate() {
                            if let Some(action) =
                                keys.iter().position(|candidate| *candidate == key)
                            {
                                self.send(Command::Trigger(track, Action::ALL[action]));
                            }
                        }
                    }
                }
            }
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Repeat After Me");
            ui.label(format!("{backend} | Four stereo loop tracks"));
            if !self.shared.online.load(Ordering::Relaxed) {
                ui.colored_label(Color32::YELLOW, "Audio is inactive. Start the audio server or host.");
            }
            if self.shared.sample_rate_changed.load(Ordering::Relaxed) {
                ui.colored_label(Color32::RED, "JACK sample rate changed. Restart the application.");
            }
            let xruns = self.shared.xruns.load(Ordering::Relaxed);
            if xruns > 0 {
                ui.colored_label(Color32::YELLOW, format!("Audio underruns: {xruns}. Increase the server buffer size."));
            }
            ui.horizontal(|ui| {
                ui.label("Maximum recording duration:");
                ui.add(egui::DragValue::new(&mut self.seconds).range(1..=600).suffix(" seconds"));
                if ui.button("Apply duration (clears all tracks)").clicked() {
                    if let Err(error) = self.shared.resize(self.seconds) {
                        self.error = Some(error);
                    }
                }
            });
            ui.horizontal(|ui| {
                let active = self.shared.tempo_bpm.load();
                ui.label("Shared tempo:");
                if active == 0.0 {
                    ui.label("Waiting for the first rhythmic loop");
                }
                let mut bpm = if active > 0.0 { active } else { 120.0 };
                if ui.add(egui::DragValue::new(&mut bpm).range(40.0..=240.0)
                    .speed(0.1).max_decimals(1).suffix(" beats/min")).changed()
                {
                    self.send(Command::SetTempo(bpm));
                }
            });
            let sample_rate = self.shared.sample_rate.load(Ordering::Relaxed).max(1);
            ui.small(format!(
                "Active limit: {} s | {} Hz | Record arms, then Start records. Record again finishes.",
                self.shared.seconds.load(Ordering::Relaxed), sample_rate
            ));
            if let Some(error) = self.error.clone() {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::RED, error);
                    if ui.button("Dismiss").clicked() {
                        self.error = None;
                    }
                });
            }
            egui::ScrollArea::vertical().show(ui, |ui| {
                for track in 0..TRACKS {
                    ui.push_id(track, |ui| self.track(ui, track, sample_rate));
                    ui.add_space(6.0);
                }
                ui.small("MIDI learn: choose an action, then press a note or controller. Right-click Learn to remove its binding.");
                ui.small("Output contains loops only. Use your audio server or host for direct input monitoring.");
            });
        });
    }

    fn track(&mut self, ui: &mut egui::Ui, index: usize, sample_rate: u32) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let state = self.shared.tracks[index].state.load(Ordering::Relaxed);
            let armed = self.shared.tracks[index].armed.load(Ordering::Relaxed);
            let length = self.shared.tracks[index].length.load(Ordering::Relaxed);
            let playback_length = self.shared.tracks[index].playback_length.load(Ordering::Relaxed);
            let state_name = match state {
                1 => "Stopped",
                2 => "Playing",
                3 => "Waiting for threshold",
                4 => "Recording",
                _ => "Empty",
            };
            ui.horizontal(|ui| {
                ui.strong(format!("Track {}", index + 1));
                ui.label(format!(
                    "{state_name} | {:.2} s",
                    playback_length as f32 / sample_rate as f32
                ));
                if armed {
                    ui.colored_label(Color32::LIGHT_RED, "ARMED");
                }
                if ui.button("Clear").clicked() {
                    self.send(Command::Clear(index));
                }
            });
            ui.horizontal_wrapped(|ui| {
                for action in Action::ALL {
                    let label = format!("{action:?} [{}]", KEY_LABELS[index][action.index()]);
                    let mut button = egui::Button::new(label);
                    if action == Action::Record && armed {
                        button = button.fill(Color32::from_rgb(130, 25, 30));
                    }
                    if ui.add(button).clicked() {
                        self.send(Command::Trigger(index, action));
                    }
                    let learning =
                        self.shared.learning.load(Ordering::Relaxed) == index * 3 + action.index();
                    let response = ui
                        .small_button(if learning { "Cancel learn" } else { "Learn" })
                        .on_hover_text(self.shared.binding_label(index, action));
                    if response.clicked() {
                        self.send(Command::Learn(if learning {
                            None
                        } else {
                            Some((index, action))
                        }));
                    }
                    if response.secondary_clicked() {
                        self.send(Command::ClearBinding(index, action));
                    }
                    ui.add_space(8.0);
                }
            });
            let settings = &mut self.settings[index];
            let mut changed = false;
            ui.horizontal_wrapped(|ui| {
                changed |= ui.checkbox(&mut settings.master, "Master").changed();
                changed |= ui.checkbox(&mut settings.threshold, "Thresh").changed();
                changed |= ui.checkbox(&mut settings.tempo_sync, "Match tempo")
                    .on_hover_text("Detect this loop's tempo and match the shared tempo without changing pitch.")
                    .changed();
                changed |= ui
                    .add(
                        egui::Slider::new(&mut settings.level_db, -60.0..=0.0).text("Level (dBFS)"),
                    )
                    .changed();
                let envelope = self.shared.tracks[index].envelope.load().max(0.000_001);
                ui.label(format!("Input: {:.1} dBFS", 20.0 * envelope.log10()));
            });
            if changed {
                let settings = *settings;
                self.send(Command::Configure(index, settings));
            }
            let view = &self.shared.tracks[index];
            ui.horizontal(|ui| {
                let bpm = view.detected_bpm.load();
                if bpm > 0.0 {
                    ui.small(format!("Detected: {bpm:.1} beats/min"));
                }
                match view.tempo_status.load(Ordering::Relaxed) {
                    1 => { ui.small("Analyzing / adjusting tempo..."); }
                    3 => { ui.small("No reliable beat detected; original audio plays."); }
                    4 => { ui.colored_label(Color32::YELLOW, "Cannot match tempo; original audio plays."); }
                    2 if self.settings[index].tempo_sync => { ui.small("Tempo matched"); }
                    _ => {}
                }
            });
            let (rect, _) = ui
                .allocate_exact_size(egui::vec2(ui.available_width(), 48.0), egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 3.0, Color32::from_gray(22));
            painter.line_segment(
                [rect.left_center(), rect.right_center()],
                Stroke::new(1.0_f32, Color32::DARK_GRAY),
            );
            if length > 0 {
                let capacity = self.shared.capacity.load(Ordering::Relaxed).max(1);
                let bucket_size = capacity.div_ceil(WAVE_BINS);
                let bins = length.div_ceil(bucket_size).min(WAVE_BINS);
                for (bin, peak) in view.waveform.iter().enumerate().take(bins) {
                    let x = rect.left() + (bin as f32 + 0.5) / bins as f32 * rect.width();
                    let height = peak.load().min(1.0) * rect.height() * 0.48;
                    painter.line_segment(
                        [
                            egui::pos2(x, rect.center().y - height),
                            egui::pos2(x, rect.center().y + height),
                        ],
                        Stroke::new((rect.width() / bins as f32).max(1.0), Color32::LIGHT_BLUE),
                    );
                }
                if state == 2 {
                    let position = view.position.load(Ordering::Relaxed).min(playback_length);
                    let x = rect.left() + position as f32 / playback_length.max(1) as f32 * rect.width();
                    painter.line_segment(
                        [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                        Stroke::new(1.0_f32, Color32::WHITE),
                    );
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Engine;

    #[test]
    fn an_open_editor_refreshes_after_restoration_and_displays_state_errors() {
        let shared = Arc::new(Shared::default());
        let mut ui = LooperUi::new(shared.clone());
        let mut state = shared.capture_session();
        state.sample_rate = 100;
        state.seconds = 2;
        state.tracks[1].settings = TrackSettings {
            master: false,
            threshold: true,
            level_db: -12.0,
            tempo_sync: true,
        };
        let _engine = Engine::from_session_ref(shared.clone(), &state).unwrap();
        shared.report_error("Cannot restore plugin state.".into());
        let _ = egui::Context::default().run(Default::default(), |ctx| ui.show(ctx, "Test"));
        assert_eq!(ui.seconds, state.seconds);
        assert_eq!(ui.settings[1], state.tracks[1].settings);
        assert_eq!(ui.error.as_deref(), Some("Cannot restore plugin state."));
    }

    #[test]
    fn keyboard_shortcuts_arm_and_start_the_selected_track() {
        let shared = Arc::new(Shared::default());
        let mut engine = Engine::new(shared.clone(), 100, 1).unwrap();
        let mut ui = LooperUi::new(shared.clone());
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: [Key::D, Key::A]
                .into_iter()
                .map(|key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .collect(),
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| ui.show(ctx, "Test"));
        engine.begin_block(false);
        engine.process_frame([0.3; 2], [[0.0; 2]; TRACKS]);
        engine.publish();
        assert_eq!(shared.tracks[1].length.load(Ordering::Relaxed), 1);
        assert_eq!(shared.tracks[0].length.load(Ordering::Relaxed), 0);
    }
}
