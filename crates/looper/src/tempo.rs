use std::f32::consts::TAU;

pub const MIN_BPM: f32 = 40.0;
pub const MAX_BPM: f32 = 240.0;

pub fn valid_tempo(bpm: f32) -> bool {
    bpm == 0.0 || bpm.is_finite() && (MIN_BPM..=MAX_BPM).contains(&bpm)
}

pub fn detect(audio: &[[f32; 2]], sample_rate: u32) -> Option<f32> {
    if sample_rate < 100 || audio.len() < sample_rate as usize * 2 {
        return None;
    }
    let hop = (sample_rate as usize / 200).max(1);
    let envelope: Vec<f32> = audio[..audio.len().min(sample_rate as usize * 120)]
        .chunks(hop)
        .map(|block| {
            (block
                .iter()
                .map(|frame| frame[0] * frame[0] + frame[1] * frame[1])
                .sum::<f32>()
                / (2 * block.len()) as f32)
                .sqrt()
        })
        .collect();
    let mut novelty = vec![0.0; envelope.len()];
    let mut background = 0.0;
    for (index, &energy) in envelope.iter().enumerate() {
        novelty[index] = (energy - background).max(0.0);
        background += 0.25 * (energy - background);
    }
    let peak = novelty.iter().copied().fold(0.0, f32::max);
    let mean = envelope.iter().sum::<f32>() / envelope.len() as f32;
    if peak < 0.0001 || peak < mean * 0.08 {
        return None;
    }
    let mut onsets = Vec::new();
    for index in 1..novelty.len() - 1 {
        if novelty[index] >= peak * 0.2
            && novelty[index] >= novelty[index - 1]
            && novelty[index] > novelty[index + 1]
            && onsets.last().is_none_or(|last| index - last >= 20)
        {
            onsets.push(index);
        }
    }
    if onsets.len() < 4 {
        return None;
    }
    let mut pulses = vec![0.0_f32; novelty.len()];
    for &onset in &onsets {
        for offset in -2_isize..=2 {
            let index = onset as isize + offset;
            if (0..pulses.len() as isize).contains(&index) {
                pulses[index as usize] =
                    pulses[index as usize].max(1.0 - offset.abs() as f32 / 3.0);
            }
        }
    }
    let envelope_rate = sample_rate as f32 / hop as f32;
    let min_lag = (envelope_rate * 60.0 / MAX_BPM).ceil() as usize;
    let max_lag = ((envelope_rate * 60.0 / MIN_BPM) as usize).min(pulses.len() / 3);
    let mut best = (0.0, 0);
    for lag in min_lag..=max_lag {
        if onsets
            .windows(2)
            .filter(|pair| ((pair[1] - pair[0]) as f32 - lag as f32).abs() < lag as f32 * 0.12)
            .count()
            < 2
        {
            continue;
        }
        let mut dot = 0.0;
        let mut left = 0.0;
        let mut right = 0.0;
        for index in lag..pulses.len() {
            dot += pulses[index] * pulses[index - lag];
            left += pulses[index] * pulses[index];
            right += pulses[index - lag] * pulses[index - lag];
        }
        let correlation = dot / (left * right).sqrt().max(0.000_001);
        let bpm = envelope_rate * 60.0 / lag as f32;
        let preference = 1.0 - 0.04 * (bpm / 110.0).ln().abs();
        let score = correlation * preference;
        if score > best.0 {
            best = (score, lag);
        }
    }
    if best.0 < 0.55 {
        return None;
    }
    let mut total = 0;
    let mut beats = 0;
    for pair in onsets.windows(2) {
        let interval = pair[1] - pair[0];
        let count = (interval as f32 / best.1 as f32).round().max(1.0) as usize;
        if (interval as f32 / count as f32 - best.1 as f32).abs() < best.1 as f32 * 0.12 {
            total += interval;
            beats += count;
        }
    }
    if beats < 3 {
        return None;
    }
    let bpm = 60.0 * envelope_rate * beats as f32 / total as f32;
    valid_tempo(bpm).then_some(bpm)
}

fn allocated<T: Clone>(length: usize, value: T) -> Result<Vec<T>, String> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|error| format!("Cannot allocate tempo processing memory: {error}"))?;
    values.resize(length, value);
    Ok(values)
}

// Matching overlapping waveforms changes duration without changing the speed inside each grain.
pub fn stretch(
    audio: &[[f32; 2]],
    sample_rate: u32,
    source_bpm: f32,
    target_bpm: f32,
    max_frames: usize,
    cancelled: impl Fn() -> bool,
) -> Result<Option<Vec<[f32; 2]>>, String> {
    if audio.is_empty()
        || sample_rate == 0
        || !valid_tempo(source_bpm)
        || source_bpm == 0.0
        || !valid_tempo(target_bpm)
        || target_bpm == 0.0
    {
        return Err(
            "Tempo matching needs recorded audio and valid source and target tempos.".into(),
        );
    }
    let ratio = f64::from(source_bpm) / f64::from(target_bpm);
    let length = (audio.len() as f64 * ratio).round().max(1.0) as usize;
    if length > max_frames {
        return Err(
            "The adjusted loop exceeds the maximum recording duration. Increase the target tempo."
                .into(),
        );
    }
    let mut output = allocated(length, [0.0; 2])?;
    if (ratio - 1.0).abs() < 0.000_01 {
        output.copy_from_slice(audio);
        return Ok(Some(output));
    }
    let mut weights = allocated(length, 0.0_f32)?;
    let window = (sample_rate as usize / 25).max(32).min(audio.len());
    let hop = (window / 4).max(1);
    let grains = length.div_ceil(hop);
    let radius = (sample_rate as usize / 125).max(1) as isize;
    let search_step = (sample_rate as usize / 4000).max(1);
    let sample_step = (window / 96).max(1);
    let window_weights: Vec<f32> = (0..window)
        .map(|index| 0.5 - 0.5 * (TAU * index as f32 / window as f32).cos())
        .collect();
    let source_len = audio.len() as isize;
    let at = |position: isize| audio[position.rem_euclid(source_len) as usize];
    let mut previous = 0_isize;
    let mut previous_output = 0;
    for grain in 0..grains {
        if cancelled() {
            return Ok(None);
        }
        let position = grain * length / grains;
        let desired = (position as f64 / ratio).round() as isize - window as isize / 2;
        let mut selected = desired;
        if grain > 0 {
            let shift = position - previous_output;
            let reference = previous + shift as isize;
            let mut best = f64::NEG_INFINITY;
            for offset in (-radius..=radius).step_by(search_step) {
                let mut dot = 0.0_f64;
                let mut left = 0.0;
                let mut right = 0.0;
                for sample in (0..window - shift.min(window)).step_by(sample_step) {
                    let a = at(reference + sample as isize);
                    let b = at(desired + offset + sample as isize);
                    for channel in 0..2 {
                        dot += f64::from(a[channel]) * f64::from(b[channel]);
                        left += f64::from(a[channel]).powi(2);
                        right += f64::from(b[channel]).powi(2);
                    }
                }
                let score = dot / (left * right).sqrt().max(1.0e-12)
                    - 0.002 * (offset as f64 / radius as f64).abs();
                if score > best {
                    best = score;
                    selected = desired + offset;
                }
            }
        }
        for (sample, &weight) in window_weights.iter().enumerate() {
            let target = (position as isize + sample as isize - window as isize / 2)
                .rem_euclid(length as isize) as usize;
            let frame = at(selected + sample as isize);
            for (output, input) in output[target].iter_mut().zip(frame) {
                *output += input * weight;
            }
            weights[target] += weight;
        }
        previous = selected;
        previous_output = position;
    }
    for (frame, weight) in output.iter_mut().zip(weights) {
        for sample in frame {
            *sample /= weight.max(0.000_001);
        }
    }
    Ok(Some(output))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn clicks(bpm: f32, seconds: usize, sample_rate: usize) -> Vec<[f32; 2]> {
        (0..seconds * sample_rate)
            .map(|index| {
                let beat = (sample_rate as f32 * 60.0 / bpm).round() as usize;
                let position = index % beat;
                let value = if position < sample_rate / 50 {
                    (TAU * 220.0 * position as f32 / sample_rate as f32).sin()
                        * (1.0 - position as f32 / (sample_rate / 50) as f32)
                } else {
                    0.0
                };
                [value, -value]
            })
            .collect()
    }

    #[test]
    fn detects_regular_beats_and_rejects_audio_without_a_reliable_pulse() {
        for bpm in [40.0, 60.0, 90.0, 97.0, 120.0, 128.0, 150.0, 180.0, 240.0] {
            let actual = detect(&clicks(bpm, 12, 8000), 8000)
                .unwrap_or_else(|| panic!("No tempo detected for {bpm}"));
            assert!((actual - bpm).abs() < 1.0, "{bpm}: {actual}");
        }
        assert!(detect(&vec![[0.0; 2]; 80000], 8000).is_none());
        assert!(detect(&clicks(120.0, 1, 8000), 8000).is_none());
        let tone: Vec<_> = (0..80000)
            .map(|index| [(TAU * 440.0 * index as f32 / 8000.0).sin(); 2])
            .collect();
        assert!(detect(&tone, 8000).is_none());
    }

    #[test]
    fn stretching_changes_duration_but_preserves_pitch_and_stereo_phase() {
        let rate = 8000;
        let audio: Vec<_> = (0..rate * 2)
            .map(|index| {
                let value = (TAU * 440.0 * index as f32 / rate as f32).sin();
                [value, -value]
            })
            .collect();
        for target in [80.0, 160.0] {
            let output = stretch(&audio, rate, 120.0, target, 40000, || false)
                .unwrap()
                .unwrap();
            assert_eq!(
                output.len(),
                (audio.len() as f32 * 120.0 / target).round() as usize
            );
            assert!(output
                .iter()
                .all(|frame| frame[0].is_finite() && frame[0] == -frame[1]));
            let crossings = output
                .windows(2)
                .filter(|pair| pair[0][0] <= 0.0 && pair[1][0] > 0.0)
                .count();
            let pitch = crossings as f32 * rate as f32 / output.len() as f32;
            assert!((pitch - 440.0).abs() < 5.0, "{target}: {pitch}");
            let rms = (output.iter().map(|frame| frame[0].powi(2)).sum::<f32>()
                / output.len() as f32)
                .sqrt();
            assert!(rms > 0.5 && rms < 0.8, "{rms}");
        }
        assert_eq!(
            stretch(&audio, rate, 120.0, 120.0, 40000, || false)
                .unwrap()
                .unwrap(),
            audio
        );
        assert!(stretch(&audio, rate, 120.0, 80.0, 100, || false).is_err());
        assert!(stretch(&audio, rate, 120.0, 200.0, 40000, || true)
            .unwrap()
            .is_none());
        assert!(stretch(&audio, rate, 120.0, 0.0, 40000, || false).is_err());
    }

    #[test]
    fn stretched_beats_follow_the_target_tempo() {
        let original = clicks(90.0, 8, 8000);
        let stretched = stretch(&original, 8000, 90.0, 120.0, 80000, || false)
            .unwrap()
            .unwrap();
        let detected = detect(&stretched, 8000).unwrap();
        assert!((detected - 120.0).abs() < 2.0, "{detected}");
    }
}
