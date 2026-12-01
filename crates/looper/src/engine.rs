use crossbeam_queue::ArrayQueue;
use std::array;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

pub const TRACKS: usize = 4;
pub const WAVE_BINS: usize = 256;
pub const DEFAULT_SECONDS: u32 = 60;
const MAX_STORAGE_BYTES: usize = 512 * 1024 * 1024;
const NO_BINDING: usize = usize::MAX;

pub struct AtomicSample(AtomicU32);

impl AtomicSample {
    fn new(value: f32) -> Self {
        Self(AtomicU32::new(value.to_bits()))
    }

    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    fn store(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Record,
}

impl Action {
    pub const ALL: [Self; 3] = [Self::Start, Self::Stop, Self::Record];

    pub fn index(self) -> usize {
        match self {
            Self::Start => 0,
            Self::Stop => 1,
            Self::Record => 2,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct TrackSettings {
    pub master: bool,
    pub threshold: bool,
    pub level_db: f32,
}

impl Default for TrackSettings {
    fn default() -> Self {
        Self {
            master: true,
            threshold: false,
            level_db: -24.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiEvent {
    pub channel: u8,
    pub number: u8,
    pub controller: bool,
    pub active: bool,
}

impl MidiEvent {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 3 || bytes[1] > 127 || bytes[2] > 127 {
            return None;
        }
        let kind = bytes[0] & 0xf0;
        match kind {
            0x80 | 0x90 | 0xb0 => Some(Self {
                channel: bytes[0] & 0x0f,
                number: bytes[1],
                controller: kind == 0xb0,
                active: kind != 0x80 && bytes[2] != 0,
            }),
            _ => None,
        }
    }

    fn key(self) -> usize {
        usize::from(self.controller) * 2048
            + usize::from(self.channel) * 128
            + usize::from(self.number)
    }
}

pub enum Command {
    Trigger(usize, Action),
    Configure(usize, TrackSettings),
    Learn(Option<(usize, Action)>),
    ClearBinding(usize, Action),
    Clear(usize),
}

pub struct TrackView {
    pub state: AtomicUsize,
    pub armed: AtomicBool,
    pub length: AtomicUsize,
    pub position: AtomicUsize,
    pub envelope: AtomicSample,
    pub waveform: [AtomicSample; WAVE_BINS],
    pub bindings: [AtomicUsize; 3],
    pub master: AtomicBool,
    pub threshold: AtomicBool,
    pub level_db: AtomicSample,
}

impl Default for TrackView {
    fn default() -> Self {
        Self {
            state: AtomicUsize::new(0),
            armed: AtomicBool::new(false),
            length: AtomicUsize::new(0),
            position: AtomicUsize::new(0),
            envelope: AtomicSample::new(0.0),
            waveform: array::from_fn(|_| AtomicSample::new(0.0)),
            bindings: array::from_fn(|_| AtomicUsize::new(NO_BINDING)),
            master: AtomicBool::new(true),
            threshold: AtomicBool::new(false),
            level_db: AtomicSample::new(-24.0),
        }
    }
}

pub struct Shared {
    pub tracks: [TrackView; TRACKS],
    pub sample_rate: AtomicU32,
    pub capacity: AtomicUsize,
    pub seconds: AtomicU32,
    pub learning: AtomicUsize,
    pub online: AtomicBool,
    pub sample_rate_changed: AtomicBool,
    pub resize_rejected: AtomicBool,
    pub xruns: AtomicUsize,
    commands: ArrayQueue<Command>,
    replacement: ArrayQueue<Storage>,
    retired: ArrayQueue<Storage>,
    resizing: AtomicBool,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            tracks: array::from_fn(|_| TrackView::default()),
            sample_rate: AtomicU32::new(48_000),
            capacity: AtomicUsize::new(0),
            seconds: AtomicU32::new(DEFAULT_SECONDS),
            learning: AtomicUsize::new(NO_BINDING),
            online: AtomicBool::new(false),
            sample_rate_changed: AtomicBool::new(false),
            resize_rejected: AtomicBool::new(false),
            xruns: AtomicUsize::new(0),
            commands: ArrayQueue::new(128),
            replacement: ArrayQueue::new(1),
            retired: ArrayQueue::new(1),
            resizing: AtomicBool::new(false),
        }
    }
}

impl Shared {
    pub fn send(&self, command: Command) -> Result<(), &'static str> {
        let track = match &command {
            Command::Trigger(track, _)
            | Command::Configure(track, _)
            | Command::ClearBinding(track, _)
            | Command::Clear(track) => Some(*track),
            Command::Learn(target) => target.map(|(track, _)| track),
        };
        if track.is_some_and(|track| track >= TRACKS) {
            return Err("The selected track does not exist.");
        }
        if matches!(&command, Command::Configure(_, settings) if !settings.level_db.is_finite()) {
            return Err("The recording threshold must be a finite number.");
        }
        self.commands
            .push(command)
            .map_err(|_| "The control queue is full. Try again.")
    }

    pub fn resize(&self, seconds: u32) -> Result<(), String> {
        if self.resizing.swap(true, Ordering::AcqRel) {
            return Err("A duration change is already pending.".into());
        }
        let result =
            Storage::new(self.sample_rate.load(Ordering::Relaxed), seconds).and_then(|storage| {
                self.replacement
                    .push(storage)
                    .map_err(|_| "A duration change is already queued.".into())
            });
        if result.is_err() {
            self.resizing.store(false, Ordering::Release);
        }
        result
    }

    pub fn collect_retired(&self) {
        if self.retired.pop().is_some() {
            self.resizing.store(false, Ordering::Release);
        }
    }

    pub fn binding_label(&self, track: usize, action: Action) -> String {
        let key = self.tracks[track].bindings[action.index()].load(Ordering::Relaxed);
        if key == NO_BINDING {
            return "Unassigned".into();
        }
        let kind = if key >= 2048 { "CC" } else { "Note" };
        format!("Ch {} {kind} {}", (key % 2048) / 128 + 1, key % 128)
    }
}

struct Storage {
    audio: [Vec<[f32; 2]>; TRACKS],
    seconds: u32,
    sample_rate: u32,
}

impl Storage {
    fn new(sample_rate: u32, seconds: u32) -> Result<Self, String> {
        if !(1..=600).contains(&seconds) || sample_rate == 0 {
            return Err(
                "Use a duration between 1 and 600 seconds and a positive sample rate.".into(),
            );
        }
        let frames = (sample_rate as usize)
            .checked_mul(seconds as usize)
            .ok_or("The recording duration is too large.")?;
        if frames > MAX_STORAGE_BYTES / (TRACKS * std::mem::size_of::<[f32; 2]>()) {
            return Err("This duration exceeds the 512 MiB recording memory limit.".into());
        }
        let mut audio = array::from_fn(|_| Vec::new());
        for track in &mut audio {
            track
                .try_reserve_exact(frames)
                .map_err(|error| format!("Cannot allocate recording memory: {error}"))?;
            track.resize(frames, [0.0; 2]);
        }
        Ok(Self {
            audio,
            seconds,
            sample_rate,
        })
    }

    fn capacity(&self) -> usize {
        self.audio[0].len()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum State {
    Empty,
    Stopped,
    Playing,
    Waiting,
    Recording,
}

struct Track {
    state: State,
    settings: TrackSettings,
    armed: bool,
    length: usize,
    position: usize,
    envelope: f32,
    peaks: [f32; WAVE_BINS],
}

impl Default for Track {
    fn default() -> Self {
        Self {
            state: State::Empty,
            settings: TrackSettings::default(),
            armed: false,
            length: 0,
            position: 0,
            envelope: 0.0,
            peaks: [0.0; WAVE_BINS],
        }
    }
}

pub struct Engine {
    shared: Arc<Shared>,
    storage: Storage,
    tracks: [Track; TRACKS],
    held: [bool; 4096],
    transport_playing: bool,
    envelope_decay: f32,
}

impl Engine {
    pub fn new(shared: Arc<Shared>, sample_rate: u32, seconds: u32) -> Result<Self, String> {
        let storage = Storage::new(sample_rate, seconds)?;
        shared.sample_rate.store(sample_rate, Ordering::Relaxed);
        shared.capacity.store(storage.capacity(), Ordering::Relaxed);
        shared.seconds.store(seconds, Ordering::Relaxed);
        let engine = Self {
            storage,
            tracks: array::from_fn(|index| {
                let view = &shared.tracks[index];
                Track {
                    settings: TrackSettings {
                        master: view.master.load(Ordering::Relaxed),
                        threshold: view.threshold.load(Ordering::Relaxed),
                        level_db: view.level_db.load(),
                    },
                    ..Track::default()
                }
            }),
            held: [false; 4096],
            transport_playing: false,
            envelope_decay: (-1.0 / (0.01 * sample_rate as f32)).exp(),
            shared,
        };
        for track in 0..TRACKS {
            engine.reset_waveform(track);
        }
        engine.publish();
        Ok(engine)
    }

    pub fn begin_block(&mut self, transport_playing: bool) {
        if let Some(mut replacement) = self.shared.replacement.pop() {
            let rate_matches = replacement.sample_rate == self.storage.sample_rate;
            if rate_matches {
                std::mem::swap(&mut self.storage, &mut replacement);
                for index in 0..TRACKS {
                    self.clear(index);
                }
            } else {
                self.shared.resize_rejected.store(true, Ordering::Relaxed);
            }
            // Only the GUI reclaims storage, so the audio thread never frees large buffers.
            assert!(self.shared.retired.push(replacement).is_ok());
            self.shared
                .capacity
                .store(self.storage.capacity(), Ordering::Relaxed);
            self.shared
                .seconds
                .store(self.storage.seconds, Ordering::Relaxed);
        }
        while let Some(command) = self.shared.commands.pop() {
            match command {
                Command::Trigger(track, action) if track < TRACKS => self.trigger(track, action),
                Command::Configure(track, settings) if track < TRACKS => {
                    if settings.level_db.is_finite() {
                        self.tracks[track].settings = TrackSettings {
                            level_db: settings.level_db.clamp(-60.0, 0.0),
                            ..settings
                        };
                    }
                }
                Command::Learn(target) => {
                    let target = target
                        .filter(|(track, _)| *track < TRACKS)
                        .map_or(NO_BINDING, |(track, action)| track * 3 + action.index());
                    self.shared.learning.store(target, Ordering::Relaxed);
                }
                Command::ClearBinding(track, action) if track < TRACKS => {
                    self.shared.tracks[track].bindings[action.index()]
                        .store(NO_BINDING, Ordering::Relaxed);
                }
                Command::Clear(track) if track < TRACKS => self.clear(track),
                _ => {}
            }
        }
        if transport_playing != self.transport_playing {
            self.transport_playing = transport_playing;
            let action = if transport_playing {
                Action::Start
            } else {
                Action::Stop
            };
            for track in 0..TRACKS {
                if !transport_playing
                    || !matches!(self.tracks[track].state, State::Recording | State::Waiting)
                {
                    self.trigger(track, action);
                }
            }
        }
    }

    pub fn midi(&mut self, event: MidiEvent) {
        if event.channel > 15 || event.number > 127 {
            return;
        }
        let key = event.key();
        let was_held = std::mem::replace(&mut self.held[key], event.active);
        if !event.active {
            return;
        }
        let learning = self.shared.learning.swap(NO_BINDING, Ordering::Relaxed);
        if learning != NO_BINDING {
            for view in &self.shared.tracks {
                for binding in &view.bindings {
                    if binding.load(Ordering::Relaxed) == key {
                        binding.store(NO_BINDING, Ordering::Relaxed);
                    }
                }
            }
            self.shared.tracks[learning / 3].bindings[learning % 3].store(key, Ordering::Relaxed);
            return;
        }
        if was_held {
            return;
        }
        for track in 0..TRACKS {
            for action in Action::ALL {
                if self.shared.tracks[track].bindings[action.index()].load(Ordering::Relaxed) == key
                {
                    self.trigger(track, action);
                }
            }
        }
    }

    pub fn process_frame(&mut self, master: [f32; 2], inputs: [[f32; 2]; TRACKS]) -> [f32; 2] {
        let mut output = [0.0; 2];
        let bucket_size = self.storage.capacity().div_ceil(WAVE_BINS);
        for (index, input) in inputs.into_iter().enumerate() {
            let track = &mut self.tracks[index];
            let input = if track.settings.master { master } else { input };
            let input = input.map(|sample| if sample.is_finite() { sample } else { 0.0 });
            let peak = input[0].abs().max(input[1].abs());
            track.envelope = peak.max(track.envelope * self.envelope_decay);
            if track.state == State::Waiting
                && track.envelope >= 10.0_f32.powf(track.settings.level_db / 20.0)
            {
                Self::start_recording(track, &self.shared.tracks[index]);
            }
            match track.state {
                State::Recording => {
                    self.storage.audio[index][track.length] = input;
                    let bin = track.length / bucket_size;
                    if peak > track.peaks[bin] {
                        track.peaks[bin] = peak;
                        self.shared.tracks[index].waveform[bin].store(peak);
                    }
                    track.length += 1;
                    if track.length == self.storage.capacity() {
                        track.state = State::Playing;
                        track.armed = false;
                        track.position = 0;
                    }
                }
                State::Playing if track.length > 0 => {
                    for (channel, sample) in output.iter_mut().enumerate() {
                        *sample += self.storage.audio[index][track.position][channel];
                    }
                    track.position = (track.position + 1) % track.length;
                }
                _ => {}
            }
        }
        output
    }

    pub fn publish(&self) {
        for (track, view) in self.tracks.iter().zip(&self.shared.tracks) {
            view.armed.store(track.armed, Ordering::Relaxed);
            view.length.store(track.length, Ordering::Relaxed);
            view.position.store(track.position, Ordering::Relaxed);
            view.envelope.store(track.envelope);
            view.master.store(track.settings.master, Ordering::Relaxed);
            view.threshold
                .store(track.settings.threshold, Ordering::Relaxed);
            view.level_db.store(track.settings.level_db);
            view.state.store(track.state as usize, Ordering::Relaxed);
        }
    }

    fn trigger(&mut self, index: usize, action: Action) {
        let track = &mut self.tracks[index];
        match action {
            Action::Record if track.state == State::Recording => {
                track.armed = false;
                track.position = 0;
                track.state = if track.length > 0 {
                    State::Playing
                } else {
                    State::Empty
                };
            }
            Action::Record => {
                track.armed = !track.armed;
                if !track.armed && track.state == State::Waiting {
                    track.state = if track.length > 0 {
                        State::Stopped
                    } else {
                        State::Empty
                    };
                }
            }
            Action::Start if track.state == State::Recording => {
                track.armed = false;
                track.position = 0;
                track.state = if track.length > 0 {
                    State::Playing
                } else {
                    State::Empty
                };
            }
            Action::Start if track.armed => {
                if track.settings.threshold {
                    track.state = State::Waiting;
                    track.envelope = 0.0;
                } else {
                    Self::start_recording(track, &self.shared.tracks[index]);
                }
            }
            Action::Start if track.length > 0 => {
                track.position = 0;
                track.state = State::Playing;
            }
            Action::Stop => {
                track.state = if track.length > 0 {
                    State::Stopped
                } else {
                    State::Empty
                };
                track.armed = false;
                track.position = 0;
            }
            _ => {}
        }
    }

    fn start_recording(track: &mut Track, view: &TrackView) {
        track.state = State::Recording;
        track.length = 0;
        track.position = 0;
        track.peaks.fill(0.0);
        for bin in &view.waveform {
            bin.store(0.0);
        }
    }

    fn reset_waveform(&self, index: usize) {
        for bin in &self.shared.tracks[index].waveform {
            bin.store(0.0);
        }
    }

    fn clear(&mut self, index: usize) {
        self.tracks[index] = Track {
            settings: self.tracks[index].settings,
            ..Track::default()
        };
        self.reset_waveform(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Arc<Shared>, Engine) {
        let shared = Arc::new(Shared::default());
        let engine = Engine::new(shared.clone(), 100, 1).unwrap();
        (shared, engine)
    }

    fn frame(engine: &mut Engine, value: f32) -> [f32; 2] {
        engine.process_frame([value, -value], [[0.25, 0.5]; TRACKS])
    }

    #[test]
    fn recording_requires_arm_then_start_and_loops_in_stereo() {
        let (_, mut engine) = setup();
        engine.trigger(0, Action::Record);
        assert_eq!(frame(&mut engine, 0.8), [0.0; 2]);
        assert_eq!(engine.tracks[0].length, 0);
        engine.trigger(0, Action::Start);
        frame(&mut engine, 0.8);
        frame(&mut engine, 0.4);
        engine.trigger(0, Action::Record);
        assert_eq!(frame(&mut engine, 0.0), [0.8, -0.8]);
        assert_eq!(frame(&mut engine, 0.0), [0.4, -0.4]);
        assert_eq!(frame(&mut engine, 0.0), [0.8, -0.8]);
        engine.trigger(0, Action::Stop);
        assert_eq!(frame(&mut engine, 0.0), [0.0; 2]);
        engine.trigger(0, Action::Start);
        assert_eq!(frame(&mut engine, 0.0), [0.8, -0.8]);
    }

    #[test]
    fn threshold_uses_selected_input_and_preserves_triggering_sample() {
        let (_, mut engine) = setup();
        engine.tracks[1].settings = TrackSettings {
            master: false,
            threshold: true,
            level_db: -6.0,
        };
        engine.trigger(1, Action::Record);
        engine.trigger(1, Action::Start);
        frame(&mut engine, 1.0);
        assert_eq!(engine.tracks[1].length, 0);
        engine.process_frame([0.0; 2], [[0.6, -0.7]; TRACKS]);
        assert_eq!(engine.tracks[1].length, 1);
        engine.trigger(1, Action::Stop);
        engine.trigger(1, Action::Start);
        assert_eq!(frame(&mut engine, 0.0), [0.6, -0.7]);
    }

    #[test]
    fn capacity_finishes_recording_and_builds_waveform() {
        let (shared, mut engine) = setup();
        engine.trigger(0, Action::Record);
        engine.trigger(0, Action::Start);
        for _ in 0..100 {
            frame(&mut engine, 0.75);
        }
        engine.publish();
        assert_eq!(engine.tracks[0].state, State::Playing);
        assert_eq!(frame(&mut engine, 0.0), [0.75, -0.75]);
        assert_eq!(shared.tracks[0].waveform[99].load(), 0.75);
    }

    #[test]
    fn transport_edges_start_and_stop_all_tracks_without_overriding_local_controls() {
        let (_, mut engine) = setup();
        for track in 0..TRACKS {
            engine.trigger(track, Action::Record);
        }
        engine.begin_block(true);
        frame(&mut engine, 0.2);
        engine.begin_block(false);
        assert!(engine
            .tracks
            .iter()
            .all(|track| track.state == State::Stopped));
        engine.begin_block(true);
        assert_eq!(frame(&mut engine, 0.0), [0.8, -0.8]);
        engine.trigger(0, Action::Stop);
        engine.begin_block(true);
        assert_eq!(engine.tracks[0].state, State::Stopped);
    }

    #[test]
    fn midi_learn_consumes_event_matches_channel_and_requires_release() {
        let (shared, mut engine) = setup();
        shared
            .send(Command::Learn(Some((2, Action::Record))))
            .unwrap();
        engine.begin_block(false);
        let event = MidiEvent::from_bytes(&[0xb2, 64, 127]).unwrap();
        engine.midi(event);
        assert!(!engine.tracks[2].armed);
        engine.midi(event);
        assert!(!engine.tracks[2].armed);
        engine.midi(MidiEvent {
            active: false,
            ..event
        });
        engine.midi(MidiEvent {
            channel: 1,
            ..event
        });
        assert!(!engine.tracks[2].armed);
        engine.midi(event);
        assert!(engine.tracks[2].armed);
        engine.midi(event);
        assert!(engine.tracks[2].armed);
        assert_eq!(shared.binding_label(2, Action::Record), "Ch 3 CC 64");
    }

    #[test]
    fn resize_reclaims_old_memory_outside_processing_and_clears_tracks() {
        let (shared, mut engine) = setup();
        engine.trigger(0, Action::Record);
        engine.trigger(0, Action::Start);
        frame(&mut engine, 0.5);
        shared.resize(2).unwrap();
        assert!(shared.resize(3).is_err());
        engine.begin_block(false);
        assert_eq!(engine.storage.capacity(), 200);
        assert_eq!(engine.tracks[0].length, 0);
        assert!(shared.resizing.load(Ordering::Relaxed));
        shared.collect_retired();
        assert!(!shared.resizing.load(Ordering::Relaxed));
        assert!(shared.resize(0).is_err());
        assert!(shared.resize(601).is_err());
    }

    #[test]
    fn malformed_midi_and_nonfinite_audio_do_not_poison_playback() {
        assert!(MidiEvent::from_bytes(&[0x90, 60]).is_none());
        assert!(MidiEvent::from_bytes(&[0x90, 200, 1]).is_none());
        assert!(MidiEvent::from_bytes(&[0xf0, 1, 2]).is_none());
        let (_, mut engine) = setup();
        engine.trigger(0, Action::Record);
        engine.trigger(0, Action::Start);
        frame(&mut engine, f32::NAN);
        engine.trigger(0, Action::Stop);
        engine.trigger(0, Action::Start);
        assert_eq!(frame(&mut engine, 0.0), [0.0; 2]);
    }

    #[test]
    fn simultaneous_transport_start_does_not_finish_a_queued_recording() {
        let (shared, mut engine) = setup();
        shared.send(Command::Trigger(0, Action::Record)).unwrap();
        shared.send(Command::Trigger(0, Action::Start)).unwrap();
        engine.begin_block(true);
        frame(&mut engine, 0.6);
        assert_eq!(engine.tracks[0].state, State::Recording);
        assert_eq!(engine.tracks[0].length, 1);
    }

    #[test]
    fn waiting_can_be_cancelled_without_erasing_the_previous_loop() {
        let (_, mut engine) = setup();
        engine.trigger(0, Action::Record);
        engine.trigger(0, Action::Start);
        frame(&mut engine, 0.6);
        engine.trigger(0, Action::Stop);
        engine.tracks[0].settings.threshold = true;
        engine.trigger(0, Action::Record);
        engine.trigger(0, Action::Start);
        frame(&mut engine, 0.0);
        engine.trigger(0, Action::Stop);
        engine.trigger(0, Action::Start);
        assert_eq!(frame(&mut engine, 0.0), [0.6, -0.6]);
    }

    #[test]
    fn sample_rate_changes_reject_stale_resize_buffers_and_keep_routing() {
        let (shared, mut engine) = setup();
        shared
            .send(Command::Configure(
                1,
                TrackSettings {
                    master: false,
                    ..TrackSettings::default()
                },
            ))
            .unwrap();
        engine.begin_block(false);
        engine.publish();
        shared.resize(2).unwrap();
        let mut engine = Engine::new(shared.clone(), 200, 1).unwrap();
        engine.begin_block(false);
        assert_eq!(engine.storage.capacity(), 200);
        assert_eq!(engine.storage.seconds, 1);
        assert!(!engine.tracks[1].settings.master);
        assert!(shared.resize_rejected.load(Ordering::Relaxed));
        shared.collect_retired();
        shared.resize(2).unwrap();
        engine.begin_block(false);
        assert_eq!(engine.storage.capacity(), 400);
    }

    #[test]
    fn clearing_and_invalid_controls_preserve_other_tracks() {
        let (shared, mut engine) = setup();
        assert!(shared.send(Command::Trigger(4, Action::Start)).is_err());
        assert!(shared
            .send(Command::Configure(
                0,
                TrackSettings {
                    level_db: f32::NAN,
                    ..TrackSettings::default()
                }
            ))
            .is_err());
        engine.trigger(0, Action::Record);
        engine.trigger(0, Action::Start);
        engine.trigger(1, Action::Record);
        engine.trigger(1, Action::Start);
        frame(&mut engine, 0.5);
        shared.send(Command::Clear(0)).unwrap();
        engine.begin_block(false);
        assert_eq!(engine.tracks[0].state, State::Empty);
        assert_eq!(engine.tracks[1].state, State::Recording);
    }
}
