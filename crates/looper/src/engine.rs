use crate::session::SessionState;
use crate::session::SessionTrack;
use arc_swap::ArcSwapOption;
use crossbeam_queue::ArrayQueue;
use std::array;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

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

#[derive(Clone, Copy, Debug, PartialEq)]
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
    pub revision: AtomicU64,
    pub state_generation: AtomicU64,
    state_sequence: AtomicU64,
    state_writers: AtomicUsize,
    recordings: ArcSwapOption<Storage>,
    errors: ArrayQueue<String>,
    commands: ArrayQueue<Command>,
    replacement: ArrayQueue<Arc<Storage>>,
    retired: ArrayQueue<Arc<Storage>>,
    resizing: AtomicBool,
    snapshot_requests: ArrayQueue<Box<Snapshot>>,
    snapshot_results: ArrayQueue<Box<Snapshot>>,
    snapshot_busy: AtomicBool,
    snapshot_abandoned: AtomicBool,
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
            revision: AtomicU64::new(0),
            state_generation: AtomicU64::new(0),
            state_sequence: AtomicU64::new(0),
            state_writers: AtomicUsize::new(0),
            recordings: ArcSwapOption::empty(),
            errors: ArrayQueue::new(16),
            commands: ArrayQueue::new(128),
            replacement: ArrayQueue::new(1),
            retired: ArrayQueue::new(1),
            resizing: AtomicBool::new(false),
            snapshot_requests: ArrayQueue::new(1),
            snapshot_results: ArrayQueue::new(1),
            snapshot_busy: AtomicBool::new(false),
            snapshot_abandoned: AtomicBool::new(false),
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
                    .push(Arc::new(storage))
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
        self.collect_abandoned_snapshot();
    }

    pub fn discard_pending_controls(&self) {
        while self.commands.pop().is_some() {}
        while self.replacement.pop().is_some() {}
        while self.retired.pop().is_some() {}
        self.resizing.store(false, Ordering::Release);
        self.learning.store(NO_BINDING, Ordering::Relaxed);
    }

    fn collect_abandoned_snapshot(&self) {
        if self
            .snapshot_abandoned
            .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            if self.snapshot_results.pop().is_some() {
                self.snapshot_busy.store(false, Ordering::Release);
            } else {
                self.snapshot_abandoned.store(true, Ordering::Release);
            }
        }
    }

    pub fn report_error(&self, error: String) {
        if let Err(error) = self.errors.push(error) {
            eprintln!("{error}");
        }
    }

    pub fn take_error(&self) -> Option<String> {
        self.errors.pop()
    }

    // Hosts may suspend processing before saving, so snapshots cannot depend on audio callbacks.
    pub fn capture_session(&self) -> SessionState {
        loop {
            let sequence = self.state_sequence.load(Ordering::SeqCst);
            if sequence & 1 != 0 {
                std::thread::yield_now();
                continue;
            }
            let storage = self.recordings.load_full();
            let mut state = SessionState {
                sample_rate: storage.as_ref().map_or_else(
                    || self.sample_rate.load(Ordering::Relaxed),
                    |storage| storage.sample_rate,
                ),
                seconds: storage.as_ref().map_or_else(
                    || self.seconds.load(Ordering::Relaxed),
                    |storage| storage.seconds,
                ),
                tracks: array::from_fn(|index| {
                    let view = &self.tracks[index];
                    SessionTrack {
                        settings: TrackSettings {
                            master: view.master.load(Ordering::Relaxed),
                            threshold: view.threshold.load(Ordering::Relaxed),
                            level_db: view.level_db.load(),
                        },
                        bindings: view.bindings.each_ref().map(|binding| {
                            let key = binding.load(Ordering::Relaxed);
                            (key != NO_BINDING).then_some(key as u16)
                        }),
                        audio: Vec::new(),
                    }
                }),
            };
            let lengths = self
                .tracks
                .each_ref()
                .map(|view| view.length.load(Ordering::Acquire));
            let mut consistent = true;
            if let Some(storage) = storage {
                for (index, track) in state.tracks.iter_mut().enumerate() {
                    let Some(audio) = storage.audio[index].get(..lengths[index]) else {
                        consistent = false;
                        break;
                    };
                    track.audio = audio.iter().map(AtomicFrame::load).collect();
                }
            }
            std::sync::atomic::fence(Ordering::SeqCst);
            if consistent && self.state_sequence.load(Ordering::SeqCst) == sequence {
                return state;
            }
        }
    }

    pub fn snapshot(&self, timeout: Duration) -> Result<(SessionState, u64), String> {
        self.collect_abandoned_snapshot();
        if self.snapshot_busy.swap(true, Ordering::AcqRel) {
            return Err("A session snapshot is already pending.".into());
        }
        let state = match SessionState::prepare(
            self.sample_rate.load(Ordering::Relaxed),
            self.seconds.load(Ordering::Relaxed),
        ) {
            Ok(state) => state,
            Err(error) => {
                self.snapshot_busy.store(false, Ordering::Release);
                return Err(error);
            }
        };
        let request = Box::new(Snapshot {
            state,
            revision: 0,
            track: 0,
            offset: 0,
            started: false,
            error: None,
        });
        if self.snapshot_requests.push(request).is_err() {
            self.snapshot_busy.store(false, Ordering::Release);
            return Err("A session snapshot is already queued.".into());
        }
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(snapshot) = self.snapshot_results.pop() {
                self.snapshot_busy.store(false, Ordering::Release);
                return match snapshot.error {
                    Some(error) => Err(error.into()),
                    None => Ok((snapshot.state, snapshot.revision)),
                };
            }
            if Instant::now() >= deadline {
                self.snapshot_abandoned.store(true, Ordering::Release);
                return Err("Timed out waiting for audio. Check that JACK is running.".into());
            }
            std::thread::sleep(Duration::from_millis(2));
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
    audio: [Vec<AtomicFrame>; TRACKS],
    seconds: u32,
    sample_rate: u32,
}

struct AtomicFrame([AtomicU32; 2]);

impl AtomicFrame {
    fn new() -> Self {
        Self(array::from_fn(|_| AtomicU32::new(0)))
    }

    fn load(&self) -> [f32; 2] {
        self.0
            .each_ref()
            .map(|sample| f32::from_bits(sample.load(Ordering::Relaxed)))
    }

    fn store(&self, frame: [f32; 2]) {
        for (sample, value) in self.0.iter().zip(frame) {
            sample.store(value.to_bits(), Ordering::Relaxed);
        }
    }
}

// Only the engine writes persistent state; nested updates share one sequence interval.
struct StateWriteGuard(Arc<Shared>);

impl StateWriteGuard {
    fn new(shared: &Arc<Shared>) -> Self {
        if shared.state_writers.fetch_add(1, Ordering::Relaxed) == 0 {
            shared.state_sequence.fetch_add(1, Ordering::SeqCst);
        }
        Self(shared.clone())
    }
}

impl Drop for StateWriteGuard {
    fn drop(&mut self) {
        if self.0.state_writers.fetch_sub(1, Ordering::Relaxed) == 1 {
            self.0.state_sequence.fetch_add(1, Ordering::SeqCst);
        }
    }
}

pub(crate) fn recording_frames(sample_rate: u32, seconds: u32) -> Result<usize, String> {
    if !(1..=600).contains(&seconds) || sample_rate == 0 {
        return Err("Use a duration between 1 and 600 seconds and a positive sample rate.".into());
    }
    let frames = (sample_rate as usize)
        .checked_mul(seconds as usize)
        .ok_or("The recording duration is too large.")?;
    if frames > MAX_STORAGE_BYTES / (TRACKS * std::mem::size_of::<[f32; 2]>()) {
        return Err("This duration exceeds the 512 MiB recording memory limit.".into());
    }
    Ok(frames)
}

impl Storage {
    fn new(sample_rate: u32, seconds: u32) -> Result<Self, String> {
        let frames = recording_frames(sample_rate, seconds)?;
        let mut audio = array::from_fn(|_| Vec::new());
        for track in &mut audio {
            track
                .try_reserve_exact(frames)
                .map_err(|error| format!("Cannot allocate recording memory: {error}"))?;
            track.resize_with(frames, AtomicFrame::new);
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
    storage: Arc<Storage>,
    tracks: [Track; TRACKS],
    held: [bool; 4096],
    transport_playing: bool,
    envelope_decay: f32,
    snapshot: Option<Box<Snapshot>>,
}

struct Snapshot {
    state: SessionState,
    revision: u64,
    track: usize,
    offset: usize,
    started: bool,
    error: Option<&'static str>,
}

impl Engine {
    pub fn new(shared: Arc<Shared>, sample_rate: u32, seconds: u32) -> Result<Self, String> {
        let storage = Arc::new(Storage::new(sample_rate, seconds)?);
        let _write = StateWriteGuard::new(&shared);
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
            snapshot: None,
            shared,
        };
        for track in 0..TRACKS {
            engine.reset_waveform(track);
        }
        engine.shared.recordings.store(Some(engine.storage.clone()));
        engine.publish();
        Ok(engine)
    }

    pub fn from_session(shared: Arc<Shared>, state: SessionState) -> Result<Self, String> {
        Self::from_session_ref(shared, &state)
    }

    pub fn from_session_ref(shared: Arc<Shared>, state: &SessionState) -> Result<Self, String> {
        state.validate()?;
        let _write = StateWriteGuard::new(&shared);
        let mut engine = Self::new(shared, state.sample_rate, state.seconds)?;
        let bucket_size = engine.storage.capacity().div_ceil(WAVE_BINS);
        for (index, saved) in state.tracks.iter().enumerate() {
            let track = &mut engine.tracks[index];
            track.settings = saved.settings;
            track.length = saved.audio.len();
            track.state = if track.length > 0 {
                State::Stopped
            } else {
                State::Empty
            };
            for (target, frame) in engine.storage.audio[index].iter().zip(&saved.audio) {
                target.store(*frame);
            }
            for (frame, sample) in saved.audio.iter().enumerate() {
                let bin = frame / bucket_size;
                track.peaks[bin] = track.peaks[bin].max(sample[0].abs().max(sample[1].abs()));
            }
            for (peak, view) in track
                .peaks
                .iter()
                .zip(&engine.shared.tracks[index].waveform)
            {
                view.store(*peak);
            }
            for (binding, view) in saved
                .bindings
                .into_iter()
                .zip(&engine.shared.tracks[index].bindings)
            {
                view.store(binding.map_or(NO_BINDING, usize::from), Ordering::Relaxed);
            }
        }
        engine.publish();
        engine
            .shared
            .state_generation
            .fetch_add(1, Ordering::Release);
        Ok(engine)
    }

    pub fn begin_block(&mut self, transport_playing: bool) {
        self.begin_block_with_frames(transport_playing, 128);
    }

    pub fn begin_block_with_frames(&mut self, transport_playing: bool, block_frames: usize) {
        let changed = !self.shared.replacement.is_empty()
            || !self.shared.commands.is_empty()
            || transport_playing != self.transport_playing;
        if !changed {
            self.advance_snapshot(block_frames);
            return;
        }
        let write = StateWriteGuard::new(&self.shared);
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
            self.shared.recordings.store(Some(self.storage.clone()));
        }
        while let Some(command) = self.shared.commands.pop() {
            match command {
                Command::Trigger(track, action) if track < TRACKS => self.trigger(track, action),
                Command::Configure(track, settings) if track < TRACKS => {
                    if settings.level_db.is_finite() {
                        let settings = TrackSettings {
                            level_db: settings.level_db.clamp(-60.0, 0.0),
                            ..settings
                        };
                        if self.tracks[track].settings != settings {
                            self.tracks[track].settings = settings;
                            self.shared.revision.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                Command::Learn(target) => {
                    let target = target
                        .filter(|(track, _)| *track < TRACKS)
                        .map_or(NO_BINDING, |(track, action)| track * 3 + action.index());
                    self.shared.learning.store(target, Ordering::Relaxed);
                }
                Command::ClearBinding(track, action) if track < TRACKS => {
                    if self.shared.tracks[track].bindings[action.index()]
                        .swap(NO_BINDING, Ordering::Relaxed)
                        != NO_BINDING
                    {
                        self.shared.revision.fetch_add(1, Ordering::Relaxed);
                    }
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
        self.publish();
        drop(write);
        self.advance_snapshot(block_frames);
    }

    fn advance_snapshot(&mut self, block_frames: usize) {
        let Some(mut snapshot) = self
            .snapshot
            .take()
            .or_else(|| self.shared.snapshot_requests.pop())
        else {
            return;
        };
        if !snapshot.started {
            snapshot.started = true;
            snapshot.revision = self.shared.revision.load(Ordering::Relaxed);
            if snapshot.state.sample_rate != self.storage.sample_rate
                || snapshot.state.seconds != self.storage.seconds
            {
                snapshot.error =
                    Some("The recording duration changed while preparing the save. Try again.");
            } else {
                for (index, saved) in snapshot.state.tracks.iter_mut().enumerate() {
                    saved.audio.truncate(self.tracks[index].length);
                    saved.settings = self.tracks[index].settings;
                    saved.bindings = self.shared.tracks[index]
                        .bindings
                        .each_ref()
                        .map(|binding| {
                            let key = binding.load(Ordering::Relaxed);
                            (key != NO_BINDING).then_some(key as u16)
                        });
                }
            }
        }
        if self
            .tracks
            .iter()
            .any(|track| track.state == State::Recording)
            || snapshot.revision != self.shared.revision.load(Ordering::Relaxed)
        {
            snapshot.error =
                Some("The session changed while saving. Stop recording and save again.");
        }
        // Larger blocks need proportionally more copying to keep long session saves within the manager's timeout.
        let mut budget = block_frames.max(1).saturating_mul(256);
        while snapshot.error.is_none() && snapshot.track < TRACKS && budget > 0 {
            let audio = &mut snapshot.state.tracks[snapshot.track].audio;
            let count = (audio.len() - snapshot.offset).min(budget);
            let end = snapshot.offset + count;
            for (target, source) in audio[snapshot.offset..end]
                .iter_mut()
                .zip(&self.storage.audio[snapshot.track][snapshot.offset..end])
            {
                *target = source.load();
            }
            budget -= count;
            snapshot.offset = end;
            if end == audio.len() {
                snapshot.track += 1;
                snapshot.offset = 0;
            }
        }
        if snapshot.error.is_some() || snapshot.track == TRACKS {
            // Snapshot buffers always return to the requesting worker for reclamation.
            assert!(self.shared.snapshot_results.push(snapshot).is_ok());
        } else {
            self.snapshot = Some(snapshot);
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
            let _write = StateWriteGuard::new(&self.shared);
            for view in &self.shared.tracks {
                for binding in &view.bindings {
                    if binding.load(Ordering::Relaxed) == key {
                        binding.store(NO_BINDING, Ordering::Relaxed);
                    }
                }
            }
            self.shared.tracks[learning / 3].bindings[learning % 3].store(key, Ordering::Relaxed);
            self.shared.revision.fetch_add(1, Ordering::Relaxed);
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
                let _write = StateWriteGuard::new(&self.shared);
                Self::start_recording(track, &self.shared.tracks[index], &self.shared.revision);
            }
            match track.state {
                State::Recording => {
                    self.storage.audio[index][track.length].store(input);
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
                    let frame = self.storage.audio[index][track.position].load();
                    for (sample, value) in output.iter_mut().zip(frame) {
                        *sample += value;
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
            view.length.store(track.length, Ordering::Release);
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
        let _write = StateWriteGuard::new(&self.shared);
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
                    Self::start_recording(track, &self.shared.tracks[index], &self.shared.revision);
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
        self.publish();
    }

    fn start_recording(track: &mut Track, view: &TrackView, revision: &AtomicU64) {
        revision.fetch_add(1, Ordering::Relaxed);
        track.state = State::Recording;
        track.length = 0;
        view.length.store(0, Ordering::Release);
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
        let _write = StateWriteGuard::new(&self.shared);
        self.shared.revision.fetch_add(1, Ordering::Relaxed);
        self.tracks[index] = Track {
            settings: self.tracks[index].settings,
            ..Track::default()
        };
        self.reset_waveform(index);
        self.publish();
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

    #[test]
    fn host_snapshots_remain_consistent_during_recording_replacement_and_resizing() {
        let (shared, mut engine) = setup();
        let stop = AtomicBool::new(false);
        let ready = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                ready.wait();
                for generation in 1..=1000 {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let seconds = generation % 2 + 1;
                    shared.resize(seconds).unwrap();
                    engine.begin_block(false);
                    shared.collect_retired();
                    engine.trigger(0, Action::Record);
                    engine.trigger(0, Action::Start);
                    for _ in 0..seconds * 75 {
                        frame(&mut engine, generation as f32);
                        engine.publish();
                    }
                    engine.trigger(0, Action::Stop);
                    std::thread::yield_now();
                }
            });
            ready.wait();
            for _ in 0..300 {
                let state = shared.capture_session();
                state.validate().unwrap();
                let audio = &state.tracks[0].audio;
                if let Some(first) = audio.first() {
                    assert_eq!(first[0], -first[1]);
                    assert!(audio.iter().all(|frame| frame == first));
                }
                assert!(state.tracks[1..].iter().all(|track| track.audio.is_empty()));
            }
            stop.store(true, Ordering::Release);
        });
        assert_eq!(shared.state_sequence.load(Ordering::SeqCst) & 1, 0);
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

    #[test]
    fn snapshots_span_blocks_without_interrupting_playback_and_restore_stopped() {
        let shared = Arc::new(Shared::default());
        let mut state = SessionState::prepare(48_000, 1).unwrap();
        for track in &mut state.tracks {
            track.audio = vec![[0.125, -0.25]; 40_000];
        }
        state.tracks[2].settings.master = false;
        state.tracks[2].bindings[0] = Some(60);
        let mut engine = Engine::from_session(shared.clone(), state).unwrap();
        assert!(engine
            .tracks
            .iter()
            .all(|track| track.state == State::Stopped));
        for track in 0..TRACKS {
            engine.trigger(track, Action::Start);
        }
        let requester = shared.clone();
        let worker = std::thread::spawn(move || requester.snapshot(Duration::from_secs(2)));
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut blocks = 0;
        while !worker.is_finished() {
            assert!(Instant::now() < deadline);
            engine.begin_block(false);
            assert_eq!(frame(&mut engine, 0.0), [0.5, -1.0]);
            blocks += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        let (state, _) = worker.join().unwrap().unwrap();
        assert!(blocks > 1);
        assert_eq!(state.tracks[0].audio.len(), 40_000);
        assert_eq!(state.tracks[0].audio[39_999], [0.125, -0.25]);
        assert!(!state.tracks[2].settings.master);
        assert_eq!(state.tracks[2].bindings[0], Some(60));
        let restored = Engine::from_session(Arc::new(Shared::default()), state).unwrap();
        assert!(restored
            .tracks
            .iter()
            .all(|track| track.state == State::Stopped));
        assert!(restored.tracks.iter().all(|track| !track.armed));
        assert_eq!(restored.shared.tracks[0].waveform[0].load(), 0.25);
    }

    #[test]
    fn a_timed_out_snapshot_can_be_reclaimed_and_retried() {
        let (shared, mut engine) = setup();
        assert!(shared.snapshot(Duration::ZERO).is_err());
        engine.begin_block(false);
        shared.collect_retired();
        assert!(!shared.snapshot_busy.load(Ordering::Relaxed));
        let requester = shared.clone();
        let worker = std::thread::spawn(move || requester.snapshot(Duration::from_secs(2)));
        let deadline = Instant::now() + Duration::from_secs(3);
        while !worker.is_finished() {
            assert!(Instant::now() < deadline);
            engine.begin_block(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(worker.join().unwrap().is_ok());
    }

    #[test]
    fn editing_a_loop_during_a_snapshot_rejects_the_inconsistent_copy() {
        let shared = Arc::new(Shared::default());
        let mut state = SessionState::prepare(48_000, 1).unwrap();
        state.tracks[0].audio.truncate(40_000);
        for track in &mut state.tracks[1..] {
            track.audio.clear();
        }
        let mut engine = Engine::from_session(shared.clone(), state).unwrap();
        let requester = shared.clone();
        let worker = std::thread::spawn(move || requester.snapshot(Duration::from_secs(2)));
        let deadline = Instant::now() + Duration::from_secs(3);
        while engine.snapshot.is_none() {
            assert!(Instant::now() < deadline);
            engine.begin_block(false);
            std::thread::sleep(Duration::from_millis(1));
        }
        shared.send(Command::Clear(0)).unwrap();
        engine.begin_block(false);
        let error = worker.join().unwrap().unwrap_err();
        assert!(error.contains("session changed"));
    }

    #[test]
    fn large_audio_blocks_copy_proportionally_more_session_audio() {
        let shared = Arc::new(Shared::default());
        let state = SessionState::prepare(48_000, 1).unwrap();
        let mut engine = Engine::from_session(shared.clone(), state).unwrap();
        let requester = shared.clone();
        let worker = std::thread::spawn(move || requester.snapshot(Duration::from_secs(2)));
        let deadline = Instant::now() + Duration::from_secs(3);
        while shared.snapshot_requests.is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        engine.begin_block_with_frames(false, 4096);
        let (snapshot, _) = worker.join().unwrap().unwrap();
        assert_eq!(snapshot.tracks[0].audio.len(), 48_000);
        assert_eq!(snapshot.tracks[3].audio.len(), 48_000);
    }
}
