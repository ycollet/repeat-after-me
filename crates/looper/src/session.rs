use crate::engine::{recording_frames, TrackSettings, TRACKS};
use crate::tempo;
use std::array;
use std::io::{self, Read, Write};

const MAGIC: &[u8; 8] = b"RAMLOOP\0";
const VERSION: u32 = 2;

#[derive(Debug, PartialEq)]
pub struct SessionTrack {
    pub settings: TrackSettings,
    pub bindings: [Option<u16>; 3],
    pub audio: Vec<[f32; 2]>,
}

#[derive(Debug, PartialEq)]
pub struct SessionState {
    pub sample_rate: u32,
    pub seconds: u32,
    pub tempo_bpm: f32,
    pub tracks: [SessionTrack; TRACKS],
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn read_bytes<const N: usize>(reader: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes)?;
    Ok(bytes)
}

impl SessionState {
    pub fn resampled(&self, sample_rate: u32) -> Result<Self, String> {
        self.validate()?;
        let capacity = recording_frames(sample_rate, self.seconds)?;
        let mut state = Self {
            sample_rate,
            seconds: self.seconds,
            tempo_bpm: self.tempo_bpm,
            tracks: array::from_fn(|index| SessionTrack {
                settings: self.tracks[index].settings,
                bindings: self.tracks[index].bindings,
                audio: Vec::new(),
            }),
        };
        for (target, source) in state.tracks.iter_mut().zip(&self.tracks) {
            if source.audio.is_empty() {
                continue;
            }
            let length = ((source.audio.len() as u64 * u64::from(sample_rate)
                + u64::from(self.sample_rate) / 2)
                / u64::from(self.sample_rate))
            .max(1) as usize;
            if length > capacity {
                return Err("The resampled loop exceeds the recording duration.".into());
            }
            target
                .audio
                .try_reserve_exact(length)
                .map_err(|error| format!("Cannot allocate resampled audio: {error}"))?;
            for frame in 0..length {
                let position = frame as f64 * f64::from(self.sample_rate) / f64::from(sample_rate);
                let left = (position as usize).min(source.audio.len() - 1);
                let right = (left + 1) % source.audio.len();
                let fraction = position.fract();
                target.audio.push(array::from_fn(|channel| {
                    let a = f64::from(source.audio[left][channel]);
                    let b = f64::from(source.audio[right][channel]);
                    (a + (b - a) * fraction) as f32
                }));
            }
        }
        Ok(state)
    }

    pub(crate) fn prepare(sample_rate: u32, seconds: u32) -> Result<Self, String> {
        let frames = recording_frames(sample_rate, seconds)?;
        let mut tracks = array::from_fn(|_| SessionTrack {
            settings: TrackSettings::default(),
            bindings: [None; 3],
            audio: Vec::new(),
        });
        for track in &mut tracks {
            track
                .audio
                .try_reserve_exact(frames)
                .map_err(|error| format!("Cannot allocate session snapshot memory: {error}"))?;
            track.audio.resize(frames, [0.0; 2]);
        }
        Ok(Self {
            sample_rate,
            seconds,
            tempo_bpm: 0.0,
            tracks,
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        let frames = recording_frames(self.sample_rate, self.seconds)?;
        if !tempo::valid_tempo(self.tempo_bpm) {
            return Err("The session contains an invalid shared tempo.".into());
        }
        for track in &self.tracks {
            if track.audio.len() > frames {
                return Err("A saved loop exceeds the recording duration.".into());
            }
            if !track.settings.level_db.is_finite()
                || !(-60.0..=0.0).contains(&track.settings.level_db)
            {
                return Err("The session contains an invalid recording threshold.".into());
            }
            if track.bindings.iter().flatten().any(|key| *key >= 4096) {
                return Err("The session contains an invalid MIDI binding.".into());
            }
            if track
                .audio
                .iter()
                .flatten()
                .any(|sample| !sample.is_finite())
            {
                return Err("The session contains non-finite audio samples.".into());
            }
        }
        Ok(())
    }

    pub fn write_to(&self, writer: &mut impl Write) -> io::Result<()> {
        self.validate().map_err(invalid)?;
        writer.write_all(MAGIC)?;
        writer.write_all(&VERSION.to_le_bytes())?;
        writer.write_all(&self.sample_rate.to_le_bytes())?;
        writer.write_all(&self.seconds.to_le_bytes())?;
        writer.write_all(&self.tempo_bpm.to_le_bytes())?;
        for track in &self.tracks {
            writer.write_all(&[
                u8::from(track.settings.master),
                u8::from(track.settings.threshold),
                u8::from(track.settings.tempo_sync),
            ])?;
            writer.write_all(&track.settings.level_db.to_le_bytes())?;
            for binding in track.bindings {
                writer.write_all(&binding.unwrap_or(u16::MAX).to_le_bytes())?;
            }
            writer.write_all(&(track.audio.len() as u64).to_le_bytes())?;
            for frame in &track.audio {
                for sample in frame {
                    writer.write_all(&sample.to_le_bytes())?;
                }
            }
        }
        Ok(())
    }

    pub fn read_from(reader: &mut impl Read) -> io::Result<Self> {
        if &read_bytes::<8>(reader)? != MAGIC {
            return Err(invalid("This file is not a Repeat After Me session."));
        }
        let version = u32::from_le_bytes(read_bytes(reader)?);
        if !(1..=VERSION).contains(&version) {
            return Err(invalid("This session file version is not supported."));
        }
        let sample_rate = u32::from_le_bytes(read_bytes(reader)?);
        let seconds = u32::from_le_bytes(read_bytes(reader)?);
        let tempo_bpm = if version >= 2 {
            f32::from_le_bytes(read_bytes(reader)?)
        } else {
            0.0
        };
        let capacity = recording_frames(sample_rate, seconds).map_err(invalid)?;
        let mut state = Self {
            sample_rate,
            seconds,
            tempo_bpm,
            tracks: array::from_fn(|_| SessionTrack {
                settings: TrackSettings::default(),
                bindings: [None; 3],
                audio: Vec::new(),
            }),
        };
        for track in &mut state.tracks {
            let flags = read_bytes::<2>(reader)?;
            if flags.iter().any(|flag| *flag > 1) {
                return Err(invalid("The session contains invalid track settings."));
            }
            track.settings = TrackSettings {
                master: flags[0] != 0,
                threshold: flags[1] != 0,
                tempo_sync: if version >= 2 {
                    let [flag] = read_bytes(reader)?;
                    if flag > 1 {
                        return Err(invalid(
                            "The session contains an invalid tempo matching flag.",
                        ));
                    }
                    flag != 0
                } else {
                    false
                },
                level_db: f32::from_le_bytes(read_bytes(reader)?),
            };
            for binding in &mut track.bindings {
                let key = u16::from_le_bytes(read_bytes(reader)?);
                *binding = (key != u16::MAX).then_some(key);
            }
            let length = u64::from_le_bytes(read_bytes(reader)?);
            if length > capacity as u64 {
                return Err(invalid("A saved loop exceeds the recording duration."));
            }
            track
                .audio
                .try_reserve_exact(length as usize)
                .map_err(|error| invalid(format!("Cannot allocate saved audio: {error}")))?;
            for _ in 0..length {
                track.audio.push([
                    f32::from_le_bytes(read_bytes(reader)?),
                    f32::from_le_bytes(read_bytes(reader)?),
                ]);
            }
        }
        if reader.read(&mut [0])? != 0 {
            return Err(invalid("The session contains unexpected trailing data."));
        }
        state.validate().map_err(invalid)?;
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn example() -> SessionState {
        let mut state = SessionState::prepare(10, 1).unwrap();
        for track in &mut state.tracks {
            track.audio.clear();
        }
        state.tracks[0].audio = vec![[0.25, -0.5], [0.75, -1.0]];
        state.tracks[0].settings = TrackSettings {
            master: false,
            threshold: true,
            level_db: -12.0,
            tempo_sync: true,
        };
        state.tempo_bpm = 120.0;
        state.tracks[0].bindings = [Some(60), None, Some(2048 + 64)];
        state
    }

    #[test]
    fn round_trip_preserves_audio_settings_bindings_and_duration() {
        let state = example();
        let mut bytes = Vec::new();
        state.write_to(&mut bytes).unwrap();
        let restored = SessionState::read_from(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(restored.sample_rate, 10);
        assert_eq!(restored.seconds, 1);
        assert_eq!(restored.tempo_bpm, 120.0);
        assert!(restored.tracks[0].settings.tempo_sync);
        assert_eq!(restored.tracks[0].audio, state.tracks[0].audio);
        assert!(!restored.tracks[0].settings.master);
        assert!(restored.tracks[0].settings.threshold);
        assert_eq!(restored.tracks[0].settings.level_db, -12.0);
        assert_eq!(restored.tracks[0].bindings, state.tracks[0].bindings);
        assert!(restored.tracks[1].audio.is_empty());
    }

    #[test]
    fn rejects_corrupt_truncated_and_oversized_sessions() {
        let mut bytes = Vec::new();
        example().write_to(&mut bytes).unwrap();
        assert!(SessionState::read_from(&mut Cursor::new(&bytes[..bytes.len() - 1])).is_err());
        let mut invalid_header = bytes.clone();
        invalid_header[0] = 0;
        assert!(SessionState::read_from(&mut Cursor::new(invalid_header)).is_err());
        let mut unsupported = bytes.clone();
        unsupported[8..12].copy_from_slice(&3_u32.to_le_bytes());
        assert!(SessionState::read_from(&mut Cursor::new(unsupported)).is_err());
        let mut oversized = bytes.clone();
        oversized[37..45].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(SessionState::read_from(&mut Cursor::new(oversized)).is_err());
        bytes.push(0);
        assert!(SessionState::read_from(&mut Cursor::new(bytes)).is_err());
        let mut state = example();
        state.tracks[0].bindings[0] = Some(4096);
        assert!(state.write_to(&mut Vec::new()).is_err());
        state.tracks[0].bindings[0] = None;
        state.tracks[0].audio[0][0] = f32::NAN;
        assert!(state.write_to(&mut Vec::new()).is_err());
    }

    #[test]
    fn reads_original_sessions_without_enabling_tempo_matching() {
        let mut bytes = b"RAMLOOP\0".to_vec();
        for value in [1_u32, 100, 1] {
            bytes.extend(value.to_le_bytes());
        }
        for index in 0..TRACKS {
            bytes.extend([1, 0]);
            bytes.extend((-24.0_f32).to_le_bytes());
            bytes.extend([255; 6]);
            bytes.extend(1_u64.to_le_bytes());
            bytes.extend((index as f32).to_le_bytes());
            bytes.extend((-(index as f32)).to_le_bytes());
        }
        let state = SessionState::read_from(&mut Cursor::new(bytes)).unwrap();
        assert_eq!(state.tempo_bpm, 0.0);
        for (index, track) in state.tracks.iter().enumerate() {
            assert!(!track.settings.tempo_sync);
            assert_eq!(track.audio, [[index as f32, -(index as f32)]]);
        }
    }

    #[test]
    fn resampling_preserves_duration_stereo_and_track_controls() {
        let mut state = example();
        state.sample_rate = 2;
        state.tracks[0].audio = vec![[0.0, 0.0], [1.0, -1.0]];
        let up = state.resampled(4).unwrap();
        assert_eq!(
            up.tracks[0].audio,
            [[0.0, 0.0], [0.5, -0.5], [1.0, -1.0], [0.5, -0.5]]
        );
        assert_eq!(up.tracks[0].settings, state.tracks[0].settings);
        assert_eq!(up.tracks[0].bindings, state.tracks[0].bindings);
        assert_eq!(
            up.resampled(2).unwrap().tracks[0].audio,
            state.tracks[0].audio
        );
        assert!(state.resampled(0).is_err());
        assert!(state.resampled(u32::MAX).is_err());
    }
}
