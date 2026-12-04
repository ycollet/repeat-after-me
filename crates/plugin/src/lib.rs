mod state;

use nih_plug::prelude::*;
use nih_plug_egui::{create_egui_editor, EguiState};
use repeat_after_me::{Engine, LooperUi, MidiEvent, Shared, TRACKS};
use state::{SavedState, StateField, STATE_KEY};
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[derive(Params)]
struct LooperParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
    #[persist = "looper-state"]
    looper_state: StateField,
}

pub struct RepeatAfterMe {
    params: Arc<LooperParams>,
    shared: Arc<Shared>,
    engine: Option<Engine>,
}

impl Default for RepeatAfterMe {
    fn default() -> Self {
        let shared = Arc::new(Shared::default());
        Self {
            params: Arc::new(LooperParams {
                editor_state: EguiState::from_size(900, 800),
                looper_state: StateField(Arc::new(SavedState::new(shared.clone()))),
            }),
            shared,
            engine: None,
        }
    }
}

impl RepeatAfterMe {
    fn initialize_engine(&mut self, sample_rate: u32) -> Result<(), String> {
        let saved = self.params.looper_state.0.clone();
        let pending = saved.pending();
        if let Some(Err(error)) = &pending {
            return Err(error.clone());
        }
        if pending.is_none()
            && self.engine.is_some()
            && self.shared.sample_rate.load(Ordering::Relaxed) == sample_rate
        {
            return Ok(());
        }
        self.shared.collect_retired();
        let source = match &pending {
            Some(Ok(state)) => Some(state.clone()),
            _ if self.engine.is_some() => Some(Arc::new(self.shared.capture_session())),
            _ => None,
        };
        let resampled = source
            .as_ref()
            .filter(|state| state.sample_rate != sample_rate)
            .map(|state| state.resampled(sample_rate))
            .transpose()?;
        let engine = match resampled.as_ref().or(source.as_deref()) {
            Some(state) => Engine::from_session_ref(self.shared.clone(), state)?,
            None => Engine::new(
                self.shared.clone(),
                sample_rate,
                self.shared.seconds.load(Ordering::Relaxed),
            )?,
        };
        if pending.is_some() {
            self.shared.discard_pending_controls();
        }
        self.engine = Some(engine);
        if let Some(Ok(state)) = pending {
            saved.applied(&state);
        }
        Ok(())
    }
}

impl Plugin for RepeatAfterMe {
    const NAME: &'static str = "Repeat After Me";
    const VENDOR: &'static str = "Repeat After Me";
    const URL: &'static str = "https://github.com/ycollette/repeat-after-me";
    const EMAIL: &'static str = "";
    const VERSION: &'static str = env!("CARGO_PKG_VERSION");
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = &[AudioIOLayout {
        main_input_channels: NonZeroU32::new(2),
        main_output_channels: NonZeroU32::new(2),
        aux_input_ports: &[new_nonzero_u32(2); TRACKS],
        names: PortNames {
            main_input: Some("Master"),
            main_output: Some("Loops"),
            aux_inputs: &["Track 1", "Track 2", "Track 3", "Track 4"],
            ..PortNames::const_default()
        },
        ..AudioIOLayout::const_default()
    }];
    const MIDI_INPUT: MidiConfig = MidiConfig::MidiCCs;

    type SysExMessage = ();
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn filter_state(state: &mut PluginState) {
        match state.fields.get(STATE_KEY) {
            None => {
                let empty = Shared::default().capture_session();
                state.fields.insert(
                    STATE_KEY.into(),
                    serde_json::to_string(&state::encode(&empty))
                        .expect("Base64 is a valid JSON string."),
                );
            }
            Some(encoded) if serde_json::from_str::<String>(encoded).is_err() => {
                state
                    .fields
                    .insert(STATE_KEY.into(), "\"Invalid plugin state field\"".into());
            }
            _ => {}
        }
    }

    fn editor(&mut self, _executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        create_egui_editor(
            self.params.editor_state.clone(),
            LooperUi::new(self.shared.clone()),
            |_, _| {},
            |ctx, _, ui| ui.show(ctx, "Host audio and MIDI | Host transport"),
        )
    }

    fn initialize(
        &mut self,
        _layout: &AudioIOLayout,
        config: &BufferConfig,
        _context: &mut impl InitContext<Self>,
    ) -> bool {
        match self.initialize_engine(config.sample_rate as u32) {
            Ok(()) => {
                self.shared.online.store(true, Ordering::Relaxed);
                true
            }
            Err(error) => {
                self.params
                    .looper_state
                    .0
                    .report_error(format!("Cannot initialize looper: {error}"));
                self.shared.online.store(false, Ordering::Relaxed);
                false
            }
        }
    }

    fn deactivate(&mut self) {
        self.shared.online.store(false, Ordering::Relaxed);
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        let Some(engine) = &mut self.engine else {
            nih_error!("The host called process before initializing the looper.");
            for channel in buffer.as_slice() {
                channel.fill(0.0);
            }
            return ProcessStatus::Error("The looper is not initialized.");
        };
        engine.begin_block_with_frames(context.transport().playing, buffer.samples());
        let mut next_event = context.next_event();
        for (frame, mut channels) in buffer.iter_samples().enumerate() {
            while next_event.is_some_and(|event| event.timing() <= frame as u32) {
                if let Some(event) = next_event.and_then(midi_event) {
                    engine.midi(event);
                }
                next_event = context.next_event();
            }
            let master = [*channels.get_mut(0).unwrap(), *channels.get_mut(1).unwrap()];
            let inputs = std::array::from_fn(|track| {
                let channels = aux.inputs[track].as_slice_immutable();
                [channels[0][frame], channels[1][frame]]
            });
            let output = engine.process_frame(master, inputs);
            *channels.get_mut(0).unwrap() = output[0];
            *channels.get_mut(1).unwrap() = output[1];
        }
        engine.publish();
        ProcessStatus::KeepAlive
    }
}

fn midi_event(event: NoteEvent<()>) -> Option<MidiEvent> {
    match event {
        NoteEvent::NoteOn {
            channel,
            note,
            velocity,
            ..
        } => Some(MidiEvent {
            channel,
            number: note,
            controller: false,
            active: velocity > 0.0,
        }),
        NoteEvent::NoteOff { channel, note, .. } | NoteEvent::Choke { channel, note, .. } => {
            Some(MidiEvent {
                channel,
                number: note,
                controller: false,
                active: false,
            })
        }
        NoteEvent::MidiCC {
            channel, cc, value, ..
        } => Some(MidiEvent {
            channel,
            number: cc,
            controller: true,
            active: value > 0.0,
        }),
        _ => None,
    }
}

impl ClapPlugin for RepeatAfterMe {
    const CLAP_ID: &'static str = "org.repeat-after-me.looper";
    const CLAP_DESCRIPTION: Option<&'static str> = Some("Four-track stereo audio looper");
    const CLAP_MANUAL_URL: Option<&'static str> = Some(Self::URL);
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = &[
        ClapFeature::AudioEffect,
        ClapFeature::Stereo,
        ClapFeature::Utility,
    ];
}

impl Vst3Plugin for RepeatAfterMe {
    const VST3_CLASS_ID: [u8; 16] = *b"RepeatAfterMe001";
    const VST3_SUBCATEGORIES: &'static [Vst3SubCategory] =
        &[Vst3SubCategory::Fx, Vst3SubCategory::Tools];
}

// The pinned VST3 export macro emits expression-position semicolons.
#[allow(semicolon_in_expressions_from_non_local_macros)]
mod exports {
    use super::*;

    nih_export_clap!(RepeatAfterMe);
    nih_export_vst3!(RepeatAfterMe);
}

#[cfg(test)]
mod tests {
    use super::*;
    use repeat_after_me::engine::{Action, Command, TrackSettings};
    use repeat_after_me::session::SessionState;
    use std::collections::BTreeMap;

    fn example() -> SessionState {
        let mut state = Shared::default().capture_session();
        state.sample_rate = 100;
        state.seconds = 2;
        state.tempo_bpm = 120.0;
        for (index, track) in state.tracks.iter_mut().enumerate() {
            track.settings = TrackSettings {
                master: index % 2 == 0,
                threshold: index % 2 != 0,
                level_db: -12.0 - index as f32,
                tempo_sync: index % 2 != 0,
            };
            track.bindings = [
                Some(60 + index as u16),
                None,
                Some(2048 + 128 * index as u16 + 64),
            ];
            track.audio = (0..index + 2)
                .map(|frame| {
                    let value = (index + frame + 1) as f32 / 16.0;
                    [value, -value]
                })
                .collect();
        }
        state
    }

    fn fields(state: &SessionState) -> BTreeMap<String, String> {
        BTreeMap::from([(
            STATE_KEY.into(),
            serde_json::to_string(&state::encode(state)).unwrap(),
        )])
    }

    fn load(plugin: &RepeatAfterMe, fields: BTreeMap<String, String>) {
        let mut state = PluginState {
            version: RepeatAfterMe::VERSION.into(),
            params: Default::default(),
            fields,
        };
        RepeatAfterMe::filter_state(&mut state);
        plugin.params.deserialize_fields(&state.fields);
    }

    fn decoded(fields: &BTreeMap<String, String>) -> SessionState {
        state::decode(&serde_json::from_str::<String>(&fields[STATE_KEY]).unwrap()).unwrap()
    }

    #[test]
    fn host_state_restores_all_audio_and_controls_into_an_existing_instance() {
        let mut source = RepeatAfterMe::default();
        Arc::get_mut(&mut source.params).unwrap().editor_state = EguiState::from_size(1000, 700);
        load(&source, fields(&example()));
        source.initialize_engine(100).unwrap();
        source
            .shared
            .send(Command::Trigger(0, Action::Record))
            .unwrap();
        source
            .shared
            .send(Command::Trigger(0, Action::Start))
            .unwrap();
        let engine = source.engine.as_mut().unwrap();
        engine.begin_block(false);
        for value in [0.25, 0.5, 0.75] {
            engine.process_frame([value, -value], [[0.0; 2]; TRACKS]);
        }
        engine.publish();

        // Hosts can save suspended plugins, including the completed portion of an active recording.
        let saved = source.params.serialize_fields();
        let expected = decoded(&saved);
        assert_eq!(
            expected.tracks[0].audio,
            [[0.25, -0.25], [0.5, -0.5], [0.75, -0.75]]
        );
        assert_eq!(expected.tracks[1..], example().tracks[1..]);
        let mut target = RepeatAfterMe::default();
        target.initialize_engine(100).unwrap();
        target.shared.send(Command::Clear(1)).unwrap();
        target.shared.resize(1).unwrap();
        load(&target, saved.clone());
        target.initialize_engine(100).unwrap();
        assert_eq!(target.shared.capture_session(), expected);
        assert_eq!(
            target.params.serialize_fields()["editor-state"],
            saved["editor-state"]
        );

        let engine = target.engine.as_mut().unwrap();
        assert_eq!(engine.process_frame([0.0; 2], [[0.0; 2]; TRACKS]), [0.0; 2]);
        engine.begin_block(true);
        let first = expected.tracks.iter().fold([0.0; 2], |sum, track| {
            [sum[0] + track.audio[0][0], sum[1] + track.audio[0][1]]
        });
        assert_eq!(engine.process_frame([0.0; 2], [[0.0; 2]; TRACKS]), first);
        source
            .engine
            .as_mut()
            .unwrap()
            .process_frame([1.0, -1.0], [[0.0; 2]; TRACKS]);
        source.engine.as_ref().unwrap().publish();
        assert_eq!(decoded(&saved), expected);
        assert_eq!(
            decoded(&source.params.serialize_fields()).tracks[0]
                .audio
                .len(),
            4
        );
    }

    #[test]
    fn pending_host_state_survives_failed_activation_and_sample_rate_changes() {
        let expected = example();
        let mut plugin = RepeatAfterMe::default();
        load(&plugin, fields(&expected));
        assert_eq!(decoded(&plugin.params.serialize_fields()), expected);
        assert!(plugin.initialize_engine(u32::MAX).is_err());
        assert_eq!(decoded(&plugin.params.serialize_fields()), expected);
        plugin.initialize_engine(100).unwrap();
        assert_eq!(plugin.shared.capture_session(), expected);
        plugin.engine.as_mut().unwrap().begin_block(true);
        plugin
            .engine
            .as_mut()
            .unwrap()
            .process_frame([0.0; 2], [[0.0; 2]; TRACKS]);
        plugin.initialize_engine(100).unwrap();
        let next = expected.tracks.iter().fold([0.0; 2], |sum, track| {
            [sum[0] + track.audio[1][0], sum[1] + track.audio[1][1]]
        });
        assert_eq!(
            plugin
                .engine
                .as_mut()
                .unwrap()
                .process_frame([0.0; 2], [[0.0; 2]; TRACKS]),
            next
        );
        plugin.initialize_engine(200).unwrap();
        assert_eq!(
            plugin.shared.capture_session(),
            expected.resampled(200).unwrap()
        );
        assert_eq!(
            decoded(&plugin.params.serialize_fields()),
            expected.resampled(200).unwrap()
        );
    }

    #[test]
    fn malformed_host_states_are_rejected_and_legacy_states_restore_empty() {
        let mut plugin = RepeatAfterMe::default();
        let expected = example();
        load(&plugin, fields(&expected));
        plugin.initialize_engine(100).unwrap();
        for invalid in ["{", "42", "\"not valid base64\""] {
            load(
                &plugin,
                BTreeMap::from([(STATE_KEY.into(), invalid.into())]),
            );
            assert!(plugin.initialize_engine(100).is_err());
            assert_eq!(plugin.shared.capture_session(), expected);
            assert!(plugin
                .shared
                .take_error()
                .unwrap()
                .contains("Cannot restore plugin state"));
        }
        load(&plugin, BTreeMap::new());
        plugin.initialize_engine(100).unwrap();
        let empty = Shared::default().capture_session().resampled(100).unwrap();
        assert_eq!(plugin.shared.capture_session(), empty);
    }

    #[test]
    fn host_midi_matches_standalone_midi() {
        let note = midi_event(NoteEvent::NoteOn {
            timing: 17,
            voice_id: None,
            channel: 2,
            note: 60,
            velocity: 0.8,
        });
        assert_eq!(note, MidiEvent::from_bytes(&[0x92, 60, 100]));
        let cc = midi_event(NoteEvent::MidiCC {
            timing: 0,
            channel: 5,
            cc: 64,
            value: 1.0,
        });
        assert_eq!(cc, MidiEvent::from_bytes(&[0xb5, 64, 127]));
        let release = midi_event(NoteEvent::NoteOn {
            timing: 0,
            voice_id: None,
            channel: 2,
            note: 60,
            velocity: 0.0,
        });
        assert_eq!(release, MidiEvent::from_bytes(&[0x82, 60, 0]));
    }
}
