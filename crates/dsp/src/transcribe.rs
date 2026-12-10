//! Audio-to-MIDI transcription for Convert to MIDI: pitched parts (melody, bass) through the YIN
//! tracker in [`crate::pitch_detect`] on decimated audio, and drum hits through per-band onset
//! detection (a kick, snare and closed hi-hat on the General MIDI drum map).
//!
//! Everything here is offline: it allocates and may take a moment on long audio, so callers run it
//! outside the audio thread.

use crate::biquad::{Biquad, FilterType};
use crate::pitch_detect::{DetectedNote, yin};

/// What a recording holds, which picks the detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// One note at a time in the voice or lead range.
    Melody,
    /// One note at a time, low.
    Bass,
    /// Unpitched hits.
    Drums,
}

impl Part {
    pub const ALL: [Part; 3] = [Part::Melody, Part::Bass, Part::Drums];

    pub fn id(self) -> &'static str {
        match self {
            Part::Melody => "melody",
            Part::Bass => "bass",
            Part::Drums => "drums",
        }
    }

    pub fn from_id(id: &str) -> Option<Part> {
        Part::ALL.into_iter().find(|p| p.id() == id)
    }
}

/// General MIDI drum notes the drum detector writes.
pub const KICK: u8 = 36;
pub const SNARE: u8 = 38;
pub const CLOSED_HAT: u8 = 42;

/// Notes for `part`. Starts and ends are sample positions in `audio`.
pub fn transcribe(audio: &[f32], sample_rate: f32, part: Part) -> Vec<DetectedNote> {
    match part {
        Part::Melody => pitched(audio, sample_rate, &MELODY),
        Part::Bass => pitched(audio, sample_rate, &BASS),
        Part::Drums => drum_hits(audio, sample_rate),
    }
}

/// Settings of the pitched detector for one kind of part.
struct Range {
    min_hz: f32,
    max_hz: f32,
    /// Shortest note kept.
    min_note_secs: f32,
    /// Analysis hop.
    hop_secs: f32,
}

const MELODY: Range = Range { min_hz: 65.0, max_hz: 1600.0, min_note_secs: 0.06, hop_secs: 0.01 };
const BASS: Range = Range { min_hz: 30.0, max_hz: 400.0, min_note_secs: 0.08, hop_secs: 0.01 };
/// For telling the parts apart: the widest range, sparser frames.
const SURVEY: Range = Range { min_hz: 30.0, max_hz: 1600.0, min_note_secs: 0.0, hop_secs: 0.02 };

/// Frames quieter than this, relative to the loudest frame, are silence.
const GATE_DB: f32 = -35.0;
const YIN_THRESHOLD: f32 = 0.15;

fn rate(sample_rate: f32) -> Option<f32> {
    (1000.0..=1.0e6).contains(&sample_rate).then_some(sample_rate)
}

/// Low-passes and keeps every `factor`-th sample, so the rate is about `target` (never below it).
fn decimate(audio: &[f32], sample_rate: f32, target: f32) -> (Vec<f32>, usize) {
    let factor = ((sample_rate / target).floor() as usize).max(1);
    if factor == 1 {
        return (audio.to_vec(), 1);
    }
    let cutoff = 0.4 * sample_rate / factor as f32;
    let mut a = Biquad::design(FilterType::LowPass, cutoff, 0.54, 0.0, sample_rate);
    let mut b = Biquad::design(FilterType::LowPass, cutoff, 1.31, 0.0, sample_rate);
    let out = audio.iter().enumerate().filter_map(|(i, &x)| {
        let y = b.process_sample(a.process_sample(if x.is_finite() { x } else { 0.0 }));
        (i % factor == 0).then_some(y)
    });
    (out.collect(), factor)
}

fn rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    (frame.iter().map(|x| x * x).sum::<f32>() / frame.len() as f32).sqrt()
}

fn to_midi(hz: f32) -> u8 {
    (69.0 + 12.0 * (hz / 440.0).log2()).round().clamp(0.0, 127.0) as u8
}

/// One analysis frame: its centre (in decimated samples), pitch and level.
#[derive(Clone, Copy)]
struct Frame {
    centre: usize,
    pitch: Option<u8>,
    rms: f32,
}

/// Pitch per frame over `audio` (already decimated to `sr`).
fn frames(audio: &[f32], sr: f32, r: &Range) -> (Vec<Frame>, usize) {
    let hop = ((sr * r.hop_secs) as usize).max(1);
    // At least a little over two periods of the lowest pitch.
    let win = ((2.2 * sr / r.min_hz) as usize).max(64);
    let mut out = Vec::new();
    let mut pos = 0usize;
    while let Some(frame) = audio.get(pos..pos + win) {
        out.push(Frame { centre: pos + win / 2, pitch: None, rms: rms(frame) });
        pos += hop;
        if out.len() >= 4_000_000 {
            break;
        }
    }
    let loudest = out.iter().map(|f| f.rms).fold(0.0f32, f32::max);
    let gate = (loudest * 10f32.powf(GATE_DB / 20.0)).max(1.0e-4);
    for f in &mut out {
        if f.rms >= gate
            && let Some(frame) = audio.get(f.centre - win / 2..f.centre - win / 2 + win)
        {
            f.pitch = yin(frame, sr, r.min_hz, r.max_hz, YIN_THRESHOLD).map(to_midi);
        }
    }
    (out, hop)
}

/// A single frame that disagrees with equal neighbours takes their pitch (a glitch or a dropout).
fn smooth(frames: &mut [Frame]) {
    for i in 1..frames.len().saturating_sub(1) {
        let (Some(a), Some(b)) = (frames.get(i - 1).map(|f| f.pitch), frames.get(i + 1).map(|f| f.pitch)) else { continue };
        if a.is_some()
            && a == b
            && let Some(f) = frames.get_mut(i)
        {
            f.pitch = a;
        }
    }
}

fn pitched(audio: &[f32], sample_rate: f32, r: &Range) -> Vec<DetectedNote> {
    let Some(sr) = rate(sample_rate) else { return Vec::new() };
    let (x, factor) = decimate(audio, sr, (r.max_hz * 8.0).max(6000.0));
    let dsr = sr / factor as f32;
    let (mut fr, hop) = frames(&x, dsr, r);
    smooth(&mut fr);
    let loudest = fr.iter().map(|f| f.rms).fold(0.0f32, f32::max).max(1.0e-9);
    let min_frames = ((r.min_note_secs * dsr / hop as f32).ceil() as usize).max(2);
    let mut notes = Vec::new();
    let mut i = 0;
    while i < fr.len() {
        let Some(Frame { pitch: Some(p), centre: first, .. }) = fr.get(i).copied() else {
            i += 1;
            continue;
        };
        let mut j = i;
        let mut peak = 0.0f32;
        let mut last = first;
        while let Some(f) = fr.get(j).filter(|f| f.pitch == Some(p)) {
            peak = peak.max(f.rms);
            last = f.centre;
            j += 1;
        }
        if j - i >= min_frames {
            let start = first.saturating_sub(hop / 2) * factor;
            let end = ((last + hop / 2) * factor).min(audio.len());
            if end > start {
                notes.push(DetectedNote { start, end, pitch: p, velocity: velocity(peak / loudest) });
            }
        }
        i = j.max(i + 1);
    }
    notes
}

/// Velocity from a level relative to the loudest: 127 at the top, 2 steps per dB below it.
fn velocity(ratio: f32) -> u8 {
    let db = 20.0 * ratio.max(1.0e-6).log10();
    (127.0 + 2.0 * db).clamp(20.0, 127.0) as u8
}

/// Which part a recording most likely is: mostly unpitched sound is drums; pitched sound whose
/// median note is below C3 is bass; anything else is melody.
pub fn guess_part(audio: &[f32], sample_rate: f32) -> Part {
    let Some(sr) = rate(sample_rate) else { return Part::Melody };
    let (x, factor) = decimate(audio, sr, 6000.0);
    let (fr, _) = frames(&x, sr / factor as f32, &SURVEY);
    let loudest = fr.iter().map(|f| f.rms).fold(0.0f32, f32::max);
    let gate = (loudest * 10f32.powf(GATE_DB / 20.0)).max(1.0e-4);
    let sounding = fr.iter().filter(|f| f.rms >= gate).count();
    // Frames that hold the previous frame's note: a drum's pitch, if it has one, falls away at once.
    let held = fr.windows(2).filter(|w| matches!(w, [a, b] if a.pitch.is_some() && a.pitch == b.pitch)).count();
    let mut pitches: Vec<u8> = fr.iter().filter_map(|f| f.pitch).collect();
    if sounding == 0 {
        return Part::Melody;
    }
    if (held as f32) < 0.35 * sounding as f32 {
        return Part::Drums;
    }
    pitches.sort_unstable();
    match pitches.get(pitches.len() / 2) {
        Some(&p) if p < 48 => Part::Bass,
        _ => Part::Melody,
    }
}

/// A band the drum detector listens to.
struct Band {
    filters: Vec<Biquad>,
    energy: Vec<f32>,
}

impl Band {
    fn new(sr: f32, kind: FilterType, hz: f32, q: f32, order: usize) -> Band {
        Band { filters: (0..order).map(|_| Biquad::design(kind, hz.min(0.45 * sr), q, 0.0, sr)).collect(), energy: Vec::new() }
    }

    fn run(&mut self, audio: &[f32], hop: usize) {
        let mut acc = 0.0f32;
        let mut n = 0usize;
        for &x in audio {
            let mut y = if x.is_finite() { x } else { 0.0 };
            for f in &mut self.filters {
                y = f.process_sample(y);
            }
            acc += y * y;
            n += 1;
            if n == hop {
                self.energy.push(acc / hop as f32);
                acc = 0.0;
                n = 0;
            }
        }
    }

    fn at(&self, k: usize) -> f32 {
        self.energy.get(k).copied().unwrap_or(0.0)
    }

    /// Frames where this band's energy jumps by `rise_db` over the frames just before, at least
    /// `floor_db` below its loudest frame, no closer together than `gap` frames. Each onset is
    /// returned with the frame where its energy peaks within `peak` frames.
    fn onsets(&self, rise_db: f32, floor_db: f32, gap: usize, peak: usize) -> Vec<(usize, usize)> {
        let loudest = self.energy.iter().copied().fold(0.0f32, f32::max);
        if loudest <= 1.0e-12 {
            return Vec::new();
        }
        let floor = loudest * 10f32.powf(floor_db / 10.0);
        let eps = loudest * 1.0e-7;
        let rise = 10f32.powf(rise_db / 10.0);
        let mut out = Vec::new();
        let mut next = 0usize;
        for k in 0..self.energy.len() {
            if k < next {
                continue;
            }
            // The quietest of the three frames before; before the start is silence.
            let before = (1..=3).map(|d| k.checked_sub(d).map_or(0.0, |j| self.at(j))).fold(f32::INFINITY, f32::min);
            let e = self.at(k).max(self.at(k + 1));
            if e >= floor && e + eps >= rise * (before + eps) {
                let top = (k..(k + peak).min(self.energy.len())).max_by(|&a, &b| self.at(a).total_cmp(&self.at(b))).unwrap_or(k);
                out.push((k, top));
                next = k + gap;
            }
        }
        out
    }
}

/// Kick, snare and closed hi-hat hits. Each kind is found in its own band, so hits that land
/// together are all kept; a snare's noise reaches the hi-hat band too, so a hi-hat onset that
/// coincides with a snare is the snare.
pub fn drum_hits(audio: &[f32], sample_rate: f32) -> Vec<DetectedNote> {
    let Some(sr) = rate(sample_rate) else { return Vec::new() };
    let hop = ((sr * 0.005) as usize).max(1);
    let mut low = Band::new(sr, FilterType::LowPass, 110.0, 0.707, 2);
    let mut mid = Band::new(sr, FilterType::BandPass, 1200.0, 0.7, 2);
    let mut high = Band::new(sr, FilterType::HighPass, 7000.0, 0.707, 2);
    let mut all = Band::new(sr, FilterType::AllPass, 1000.0, 0.707, 0);
    for b in [&mut low, &mut mid, &mut high, &mut all] {
        b.run(audio, hop);
    }
    let gap = (0.05 * sr / hop as f32) as usize;
    let peak = (0.03 * sr / hop as f32).ceil() as usize;
    let near = (0.025 * sr / hop as f32).ceil() as usize;
    let share = |band: &Band, k: usize| band.at(k) / all.at(k).max(1.0e-12);

    let mut hits: Vec<(usize, u8, f32)> = Vec::new();
    for (k, top) in low.onsets(9.0, -30.0, gap, peak) {
        if share(&low, top) >= 0.2 {
            hits.push((k, KICK, low.at(top)));
        }
    }
    let snares: Vec<(usize, usize)> = mid.onsets(9.0, -30.0, gap, peak).into_iter().filter(|&(_, top)| share(&mid, top) >= 0.01).collect();
    for &(k, top) in &snares {
        hits.push((k, SNARE, mid.at(top)));
    }
    for (k, top) in high.onsets(9.0, -30.0, gap, peak) {
        if !snares.iter().any(|&(s, _)| s.abs_diff(k) <= near) {
            hits.push((k, CLOSED_HAT, high.at(top)));
        }
    }
    let length = (0.1 * sr) as usize;
    let mut notes: Vec<DetectedNote> = Vec::with_capacity(hits.len());
    for pitch in [KICK, SNARE, CLOSED_HAT] {
        let loudest = hits.iter().filter(|h| h.1 == pitch).map(|h| h.2).fold(0.0f32, f32::max).max(1.0e-12);
        for &(k, _, e) in hits.iter().filter(|h| h.1 == pitch) {
            let start = (k * hop).min(audio.len());
            let end = (start + length).min(audio.len()).max(start + 1);
            // Energy ratio → amplitude ratio.
            notes.push(DetectedNote { start, end, pitch, velocity: velocity((e / loudest).sqrt()) });
        }
    }
    notes.sort_by_key(|n| (n.start, n.pitch));
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const SR: f32 = 48_000.0;

    fn tone(hz: f32, secs: f32) -> Vec<f32> {
        (0..(secs * SR) as usize).map(|i| (i as f32 * hz * TAU / SR).sin() * 0.5).collect()
    }

    /// A rich tone (a sawtooth's first harmonics), closer to an instrument than a sine.
    fn rich(hz: f32, secs: f32) -> Vec<f32> {
        (0..(secs * SR) as usize).map(|i| (1..=6).map(|h| (i as f32 * hz * h as f32 * TAU / SR).sin() / h as f32).sum::<f32>() * 0.3).collect()
    }

    fn noise(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        (*seed as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    fn kick(len: usize) -> Vec<f32> {
        let mut ph = 0.0f32;
        (0..len)
            .map(|i| {
                let t = i as f32 / SR;
                ph += (45.0 + 60.0 * (-t * 30.0).exp()) * TAU / SR;
                ph.sin() * (-t * 12.0).exp() * 0.9
            })
            .collect()
    }

    fn snare(len: usize, seed: &mut u32) -> Vec<f32> {
        (0..len)
            .map(|i| {
                let t = i as f32 / SR;
                ((t * 190.0 * TAU).sin() * 0.4 + noise(seed) * 0.5) * (-t * 25.0).exp()
            })
            .collect()
    }

    fn hat(len: usize, seed: &mut u32) -> Vec<f32> {
        let mut hp = Biquad::design(FilterType::HighPass, 8000.0, 0.707, 0.0, SR);
        (0..len).map(|i| hp.process_sample(noise(seed)) * (-(i as f32 / SR) * 60.0).exp() * 0.6).collect()
    }

    fn mix_at(out: &mut Vec<f32>, at_secs: f32, hit: &[f32]) {
        let at = (at_secs * SR) as usize;
        if out.len() < at + hit.len() {
            out.resize(at + hit.len(), 0.0);
        }
        for (o, h) in out.iter_mut().skip(at).zip(hit) {
            *o += h;
        }
    }

    fn secs(n: usize) -> f32 {
        n as f32 / SR
    }

    #[test]
    fn a_melody_becomes_its_notes_in_time() {
        let mut a = rich(261.63, 0.3);
        a.extend(vec![0.0; 4800]);
        a.extend(rich(329.63, 0.3));
        a.extend(rich(392.0, 0.3));
        let n = transcribe(&a, SR, Part::Melody);
        assert_eq!(n.iter().map(|x| x.pitch).collect::<Vec<_>>(), vec![60, 64, 67], "{n:?}");
        // Each note starts within 30 ms of where its tone does.
        for (note, at) in n.iter().zip([0.0, 0.4, 0.7]) {
            assert!((secs(note.start) - at).abs() < 0.03, "{note:?} should start near {at}");
        }
    }

    #[test]
    fn a_bass_line_is_found_below_the_melody_range() {
        let mut a = rich(41.2, 0.4); // E1
        a.extend(rich(55.0, 0.4)); // A1
        let bass: Vec<u8> = transcribe(&a, SR, Part::Bass).iter().map(|x| x.pitch).collect();
        assert_eq!(bass, vec![28, 33]);
        // The melody detector does not reach that low.
        assert!(transcribe(&a, SR, Part::Melody).iter().all(|x| x.pitch >= 36));
    }

    #[test]
    fn louder_notes_get_higher_velocities() {
        let mut a: Vec<f32> = tone(220.0, 0.3).iter().map(|x| x * 0.1).collect();
        a.extend(tone(330.0, 0.3));
        let n = transcribe(&a, SR, Part::Melody);
        assert_eq!(n.len(), 2, "{n:?}");
        assert!(n.first().map(|x| x.velocity) < n.get(1).map(|x| x.velocity), "{n:?}");
    }

    #[test]
    fn drum_hits_are_sorted_into_kick_snare_and_hat() {
        let mut seed = 0x1234_5678;
        let mut a = Vec::new();
        let beat = 0.25;
        // Kick on 1 and 3, snare on 2 and 4, a hat on every off-beat.
        for bar in 0..2 {
            let t0 = bar as f32 * 4.0 * beat;
            for b in 0..4 {
                let t = t0 + b as f32 * beat;
                if b % 2 == 0 {
                    mix_at(&mut a, t, &kick((0.2 * SR) as usize));
                } else {
                    mix_at(&mut a, t, &snare((0.2 * SR) as usize, &mut seed));
                }
                mix_at(&mut a, t + beat / 2.0, &hat((0.05 * SR) as usize, &mut seed));
            }
        }
        let n = drum_hits(&a, SR);
        let at = |p: u8| -> Vec<f32> { n.iter().filter(|x| x.pitch == p).map(|x| secs(x.start)).collect() };
        let near = |got: Vec<f32>, want: Vec<f32>| got.len() == want.len() && got.iter().zip(&want).all(|(g, w)| (g - w).abs() < 0.02);
        let beats = |list: &[f32]| -> Vec<f32> { list.iter().map(|b| b * beat).collect() };
        assert!(near(at(KICK), beats(&[0.0, 2.0, 4.0, 6.0])), "kicks {:?}", at(KICK));
        assert!(near(at(SNARE), beats(&[1.0, 3.0, 5.0, 7.0])), "snares {:?}", at(SNARE));
        assert!(near(at(CLOSED_HAT), beats(&[0.5, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5])), "hats {:?}", at(CLOSED_HAT));
    }

    #[test]
    fn the_part_is_guessed_from_the_sound() {
        let mut seed = 7;
        let mut drums = Vec::new();
        for i in 0..8 {
            mix_at(&mut drums, i as f32 * 0.25, &if i % 2 == 0 { kick(9600) } else { snare(9600, &mut seed) });
        }
        assert_eq!(guess_part(&drums, SR), Part::Drums);
        assert_eq!(guess_part(&rich(55.0, 1.0), SR), Part::Bass);
        assert_eq!(guess_part(&rich(440.0, 1.0), SR), Part::Melody);
    }

    #[test]
    fn silence_and_bad_input_give_nothing() {
        for part in Part::ALL {
            assert!(transcribe(&vec![0.0; 48_000], SR, part).is_empty());
            assert!(transcribe(&[], SR, part).is_empty());
            assert!(transcribe(&tone(440.0, 0.2), f32::NAN, part).is_empty());
            assert!(transcribe(&[f32::NAN; 4800], SR, part).is_empty());
        }
    }
}
