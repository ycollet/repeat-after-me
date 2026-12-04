use repeat_after_me::session::SessionState;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Write};
use std::path::Path;

const STATE_FILE: &str = "session.ram";

pub fn load(path: &Path) -> io::Result<Option<SessionState>> {
    match File::open(path.join(STATE_FILE)) {
        Ok(file) => SessionState::read_from(&mut BufReader::new(file)).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn save(path: &Path, state: &SessionState) -> io::Result<()> {
    fs::create_dir_all(path)?;
    let mut temporary = tempfile::NamedTempFile::new_in(path)?;
    {
        let mut writer = BufWriter::new(temporary.as_file_mut());
        state.write_to(&mut writer)?;
        writer.flush()?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(path.join(STATE_FILE))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use repeat_after_me::session::SessionTrack;
    use repeat_after_me::TrackSettings;

    fn example() -> SessionState {
        SessionState {
            sample_rate: 100,
            seconds: 2,
            tempo_bpm: 120.0,
            tracks: std::array::from_fn(|index| SessionTrack {
                settings: TrackSettings::default(),
                bindings: [Some(60 + index as u16), None, None],
                audio: vec![[index as f32 * 0.1, -0.5]; index + 1],
            }),
        }
    }

    #[test]
    fn save_and_reload_use_only_the_assigned_directory() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("client.instance");
        assert!(load(&path).unwrap().is_none());
        save(&path, &example()).unwrap();
        let restored = load(&path).unwrap().unwrap();
        assert_eq!(restored.seconds, 2);
        for (restored, expected) in restored.tracks.iter().zip(example().tracks) {
            assert_eq!(restored.audio, expected.audio);
        }
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        assert!(path.join(STATE_FILE).is_file());
    }

    #[test]
    fn failed_save_preserves_the_previous_session() {
        let directory = tempfile::tempdir().unwrap();
        save(directory.path(), &example()).unwrap();
        let original = fs::read(directory.path().join(STATE_FILE)).unwrap();
        let mut invalid = example();
        invalid.tracks[0].audio[0][0] = f32::NAN;
        assert!(save(directory.path(), &invalid).is_err());
        assert_eq!(
            fs::read(directory.path().join(STATE_FILE)).unwrap(),
            original
        );
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }
}
