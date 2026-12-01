use nih_plug::prelude::*;
use nih_plug_egui::{create_egui_editor, EguiState};
use repeat_after_me::{Engine, LooperUi, MidiEvent, Shared, TRACKS};
use std::sync::atomic::Ordering;
use std::sync::Arc;

#[derive(Params)]
struct LooperParams {
    #[persist = "editor-state"]
    editor_state: Arc<EguiState>,
}

pub struct RepeatAfterMe {
    params: Arc<LooperParams>,
    shared: Arc<Shared>,
    engine: Option<Engine>,
}

impl Default for RepeatAfterMe {
    fn default() -> Self {
        Self {
            params: Arc::new(LooperParams {
                editor_state: EguiState::from_size(900, 800),
            }),
            shared: Arc::new(Shared::default()),
            engine: None,
        }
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
        let rate = config.sample_rate as u32;
        // Hosts may reinitialize for offline rendering without changing the sample rate.
        if self.engine.is_some() && self.shared.sample_rate.load(Ordering::Relaxed) == rate {
            self.shared.online.store(true, Ordering::Relaxed);
            return true;
        }
        self.shared.collect_retired();
        match Engine::new(
            self.shared.clone(),
            rate,
            self.shared.seconds.load(Ordering::Relaxed),
        ) {
            Ok(engine) => {
                self.engine = Some(engine);
                self.shared.online.store(true, Ordering::Relaxed);
                true
            }
            Err(error) => {
                nih_error!("Cannot initialize looper: {error}");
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
        engine.begin_block(context.transport().playing);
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
