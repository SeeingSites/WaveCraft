//! The built-in Sampler's sample: `mix.sampler_load` decodes an audio file (WAV, AIFF, FLAC, MP3,
//! OGG, anything `file.import_audio` reads) into a session source, resampled to the session rate,
//! and makes it the sample an instrument track's Sampler plays; `mix.sampler_clear` removes it.
//! The source is saved in `Audio Files/` with the session like any other audio, so a session that
//! uses a sample reopens with it. Sampler parameters (root note, key range, ADSR, loop…) are set
//! with `mix.instrument_param`, or all at once with `params` here.
//!
//! `mix.sampler_load_sfz` loads a multi-sampled instrument (an SFZ file, see [`crate::sfz`]): its
//! recordings are joined into one session source, and the keys and velocities each one covers are
//! stored as the instrument insert's state ([`soundcraft_dsp::Zones`]), so the session, its
//! bundles and undo carry the whole instrument like any other sample.
use super::{CommandSpec, bad, has_selection, str_param, tracks_required};

use crate::{Engine, EngineError, Result, cmd};
use serde_json::{Value, json};
use soundcraft_model::{Insert, TrackId, TrackKind};
use std::path::Path;

const SAMPLER: &str = "sampler";

/// Largest sample accepted (frames × channels): ten minutes of 192 kHz stereo.
const MAX_SAMPLE_VALUES: usize = 192_000 * 600 * 2;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "mix.sampler_load",
            "Load Sampler Sample",
            [],
            None,
            "{track?, path, params?: {root_note, key_low, key_high, attack, loop_mode, …}}: an instrument track plays the file through the built-in Sampler (made its instrument if it is not already) → {track, source, name, frames, channels, sample_rate}",
            has_selection,
            load
        ),
        cmd!(
            "mix.sampler_load_sfz",
            "Load Multi-Sampled Instrument",
            [],
            None,
            "{track?, path: .sfz file, params?: {attack, release, …}}: an instrument track plays a multi-sampled instrument (SFZ) through the built-in Sampler, each recording on its own keys and velocities → {track, source, name, zones, recordings, frames, channels, skipped: {reason: regions}, partial: [what plays differently]}",
            has_selection,
            load_sfz
        ),
        cmd!("mix.sampler_clear", "Clear Sampler Sample", [], None, "{track?}: the track's Sampler stops playing its sample", has_selection, clear),
    ]
}

/// The instrument track a sampler command acts on.
fn instrument_track(e: &Engine, id: &str, p: &Value) -> Result<TrackId> {
    let t = tracks_required(e, id, p)?.first().copied().ok_or_else(|| bad(id, "no track"))?;
    if e.session().track(t).map(|tr| tr.kind) != Some(TrackKind::Instrument) {
        return Err(bad(id, "only instrument tracks have a sampler"));
    }
    Ok(t)
}

/// The `params` object of a sampler command, checked against the Sampler's parameters and
/// clamped into range.
fn sampler_values(id: &str, p: &Value) -> Result<Vec<(String, f32)>> {
    let info = soundcraft_dsp::plugin_info(SAMPLER).ok_or_else(|| bad(id, "the sampler is not available"))?;
    let mut values = Vec::new();
    if let Some(v) = p.get("params") {
        let obj = v.as_object().ok_or_else(|| bad(id, "`params` must be an object"))?;
        for (k, v) in obj {
            let pi = info.param(k).ok_or_else(|| bad(id, format!("the sampler has no parameter `{k}`")))?;
            let x = v.as_f64().filter(|x| x.is_finite()).ok_or_else(|| bad(id, format!("`{k}` must be a number")))?;
            values.push((k.clone(), pi.clamp(x as f32)));
        }
    }
    Ok(values)
}

fn load(e: &mut Engine, p: &Value) -> Result<Value> {
    let id = "mix.sampler_load";
    let path = str_param(p, "path").ok_or_else(|| bad(id, "`path` required"))?.to_string();
    let t = instrument_track(e, id, p)?;
    // Validate the parameters before touching the session.
    let values = sampler_values(id, p)?;
    let bytes = crate::io::read_file(&path)?;
    let name = Path::new(&path).file_name().and_then(std::ffi::OsStr::to_str).unwrap_or("Sample").to_string();
    attach(e, t, &name, &bytes, Some(&path), values)
}

/// Decodes `bytes` (a file called `name`, for the format hint) into a new session source and
/// makes it the sample of track `t`'s Sampler, which becomes its instrument if it is not
/// already; `values` are sampler parameters to set. Fails before touching the session.
pub(crate) fn attach(e: &mut Engine, t: TrackId, name: &str, bytes: &[u8], path: Option<&str>, values: Vec<(String, f32)>) -> Result<Value> {
    let id = "mix.sampler_load";
    if e.session().track(t).map(|tr| tr.kind) != Some(TrackKind::Instrument) {
        return Err(bad(id, "only instrument tracks have a sampler"));
    }
    let info = soundcraft_dsp::plugin_info(SAMPLER).ok_or_else(|| bad(id, "the sampler is not available"))?;
    let ext = Path::new(name).extension().and_then(std::ffi::OsStr::to_str).map(str::to_ascii_lowercase);
    let (file, buf) = craft_audio::decode(bytes, ext.as_deref()).map_err(|err| EngineError::Io(format!("{name}: {err}")))?;
    if buf.frames() == 0 || buf.num_channels() == 0 {
        return Err(EngineError::Io(format!("{name}: no audio")));
    }
    let buf = crate::io::at_rate(buf, e.session().sample_rate.hz(), MAX_SAMPLE_VALUES)
        .map_err(|r| EngineError::Io(format!("{name}: {}", r.message("too long for a sample (ten minutes of 192 kHz stereo at most)"))))?;
    let channels = buf.num_channels();
    let s = e.session_mut();
    let src = crate::io::add_source(s, name, buf, path, soundcraft_model::FileFormat::of(&file));
    let (frames, rate, stem) = s.source(src).map_or((0, 0, String::new()), |x| (x.frames, x.sample_rate, x.name.clone()));
    let tr = s.track_mut(t).ok_or_else(|| bad(id, "no track"))?;
    let keep = tr.instrument.as_ref().is_some_and(|i| i.plugin == SAMPLER);
    if !keep {
        let mut ins = Insert::new(SAMPLER);
        for pi in info.params {
            ins.params.insert(pi.id.to_string(), pi.default);
        }
        tr.instrument = Some(ins);
    }
    if let Some(ins) = tr.instrument.as_mut() {
        ins.sample = Some(src);
        // One sample plays on every key: no zones from an instrument loaded before.
        ins.state = None;
        for (k, v) in values {
            ins.params.insert(k, v);
        }
    }
    Ok(json!({"track": t, "source": src, "name": stem, "frames": frames, "channels": channels, "sample_rate": rate}))
}

/// Frames of silence between two recordings in the joined sample, so a voice reading just past
/// the end of one never hears the start of the next.
const GAP: usize = 16;

pub(crate) fn load_sfz(e: &mut Engine, p: &Value) -> Result<Value> {
    let id = "mix.sampler_load_sfz";
    let path = str_param(p, "path").ok_or_else(|| bad(id, "`path` required"))?.to_string();
    let t = instrument_track(e, id, p)?;
    let overrides = sampler_values(id, p)?;
    let sfz_path = Path::new(&path);
    let dir = sfz_path.parent().unwrap_or(Path::new("")).to_path_buf();
    let text = String::from_utf8_lossy(&crate::io::read_file(&path)?).into_owned();
    let include = |name: &str| -> std::result::Result<String, String> {
        crate::io::read_file(dir.join(name)).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| e.to_string())
    };
    let inst = crate::sfz::parse(&text, &include).map_err(|m| bad(id, format!("{path}: {m}")))?;
    if inst.regions.is_empty() {
        let why: Vec<String> = inst.skipped.iter().map(|(r, n)| format!("{n} × {r}")).collect();
        return Err(bad(
            id,
            format!("{path}: no region the sampler can play ({})", if why.is_empty() { "the file has none".into() } else { why.join(", ") }),
        ));
    }
    // Decode each recording once, at the session rate, and join them.
    let rate = e.session().sample_rate.hz();
    let mut placed: std::collections::BTreeMap<String, (usize, usize, f64)> = std::collections::BTreeMap::new();
    let mut parts: Vec<craft_audio::AudioBuffer> = Vec::new();
    let mut at = 0usize;
    let mut channels: u16 = 1;
    for r in &inst.regions {
        if placed.contains_key(&r.sample) {
            continue;
        }
        let file = dir.join(&r.sample);
        let bytes = crate::io::read_file(&file)?;
        let ext = file.extension().and_then(std::ffi::OsStr::to_str).map(str::to_ascii_lowercase);
        let (_, buf) = craft_audio::decode(&bytes, ext.as_deref()).map_err(|err| EngineError::Io(format!("{}: {err}", r.sample)))?;
        if buf.frames() == 0 || buf.num_channels() == 0 {
            return Err(EngineError::Io(format!("{}: no audio", r.sample)));
        }
        let ratio = f64::from(rate) / f64::from(buf.sample_rate.max(1));
        let buf = crate::io::at_rate(buf, rate, MAX_SAMPLE_VALUES)
            .map_err(|why| EngineError::Io(format!("{}: {}", r.sample, why.message("too long for a sample"))))?;
        channels = channels.max(buf.num_channels().min(2));
        let frames = buf.frames();
        if (at + frames + GAP).saturating_mul(2) > MAX_SAMPLE_VALUES {
            return Err(bad(id, format!("{path}: the instrument's recordings are too long together (ten minutes of 192 kHz stereo at most)")));
        }
        placed.insert(r.sample.clone(), (at, frames, ratio));
        at += frames + GAP;
        parts.push(buf);
    }
    let mut joined = craft_audio::AudioBuffer::new(rate, channels, at);
    let mut offset = 0usize;
    for part in &parts {
        for (c, out) in joined.channels.iter_mut().enumerate() {
            // A mono recording plays on both sides of a stereo instrument.
            let src = part.channels.get(c).or_else(|| part.channels.first());
            if let (Some(src), Some(dst)) = (src, out.get_mut(offset..offset + part.frames())) {
                dst.copy_from_slice(src);
            }
        }
        offset += part.frames() + GAP;
    }
    let mut partial = Vec::new();
    if inst.regions.iter().any(|r| r.loop_unknown) {
        partial.push("loops marked inside the recordings are not read: those regions play unlooped".to_string());
    }
    let zones: Vec<soundcraft_dsp::Zone> = inst
        .regions
        .iter()
        .filter_map(|r| {
            let &(start, frames, ratio) = placed.get(&r.sample)?;
            let scale = |f: u64| (f as f64 * ratio).round() as u64;
            let (start, frames) = (start as u64, frames as u64);
            let end = r.end.map_or(frames, |e| scale(e.saturating_add(1)).min(frames));
            let first = scale(r.offset).min(end);
            Some(soundcraft_dsp::Zone {
                start: start + first,
                end: start + end,
                root: r.root,
                key_low: r.key_low,
                key_high: r.key_high,
                vel_low: r.vel_low,
                vel_high: r.vel_high,
                gain_db: r.gain_db,
                tune_cents: r.tune_cents,
                loop_frames: r
                    .loop_frames
                    .map(|(a, b)| (start + scale(a).min(end), start + scale(b.saturating_add(1)).min(end)))
                    .filter(|(a, b)| a < b),
                one_shot: r.one_shot,
            })
        })
        .collect();
    let map = soundcraft_dsp::Zones { zones };
    let name = sfz_path.file_stem().and_then(std::ffi::OsStr::to_str).unwrap_or("Instrument").to_string();
    let info = soundcraft_dsp::plugin_info(SAMPLER).ok_or_else(|| bad(id, "the sampler is not available"))?;
    let env = inst.envelope;
    let mut values: Vec<(String, f32)> =
        [("attack", env.attack_ms), ("decay", env.decay_ms), ("sustain", env.sustain_pct), ("release", env.release_ms)]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_string(), info.param(k)?.clamp(v?))))
            .collect();
    // Every key and velocity reaches the zones, and the zones carry their own pitch.
    for (k, v) in
        [("key_low", 0.0), ("key_high", 127.0), ("vel_low", 1.0), ("vel_high", 127.0), ("key_track", 1.0), ("start", 0.0), ("play_mode", 0.0)]
    {
        values.push((k.to_string(), v));
    }
    values.extend(overrides);
    let (frames, count) = (joined.frames(), map.zones.len());
    let s = e.session_mut();
    let src = crate::io::add_source(s, &name, joined, None, soundcraft_model::FileFormat::Wav);
    let tr = s.track_mut(t).ok_or_else(|| bad(id, "no track"))?;
    if !tr.instrument.as_ref().is_some_and(|i| i.plugin == SAMPLER) {
        let mut ins = Insert::new(SAMPLER);
        for pi in info.params {
            ins.params.insert(pi.id.to_string(), pi.default);
        }
        tr.instrument = Some(ins);
    }
    if let Some(ins) = tr.instrument.as_mut() {
        ins.sample = Some(src);
        ins.set_state_bytes(map.to_text().as_bytes());
        ins.preset = name.clone();
        for (k, v) in values {
            ins.params.insert(k, v);
        }
    }
    Ok(json!({
        "track": t, "source": src, "name": name, "zones": count, "recordings": parts.len(),
        "frames": frames, "channels": channels, "skipped": inst.skipped, "partial": partial,
    }))
}

fn clear(e: &mut Engine, p: &Value) -> Result<Value> {
    let id = "mix.sampler_clear";
    let t = instrument_track(e, id, p)?;
    let ins = e.session_mut().track_mut(t).and_then(|tr| tr.instrument.as_mut()).filter(|i| i.plugin == SAMPLER);
    let ins = ins.ok_or_else(|| bad(id, "the track's instrument is not the sampler"))?;
    let had = ins.sample.take();
    ins.state = None;
    Ok(json!({"track": t, "cleared": had}))
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use craft_audio::{AudioBuffer, BitDepth, EncodeFormat, EncodeOptions};
    use serde_json::json;
    use soundcraft_midi::{Note, Sequence};
    use soundcraft_model::{Clip, TrackId};
    use soundcraft_time::{Range, TICKS_PER_QUARTER};
    use std::path::PathBuf;

    /// A scratch folder for one test.
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc-sampler-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Writes a generated tone (no recorded or third-party audio) as a 16-bit WAV.
    fn tone_wav(path: &std::path::Path, freq: f32, rate: u32, secs: f32, channels: usize) {
        let n = (rate as f32 * secs) as usize;
        let one: Vec<f32> = (0..n).map(|i| 0.5 * (std::f32::consts::TAU * freq * i as f32 / rate as f32).sin()).collect();
        let buf = AudioBuffer { sample_rate: rate, channels: vec![one; channels] };
        let opts = EncodeOptions::new(craft_audio::EncodeFormat::Wav).with_bit_depth(BitDepth::Int16);
        std::fs::write(path, craft_audio::encode(&buf, &opts).unwrap()).unwrap();
    }

    fn instrument_track(e: &mut Engine) -> TrackId {
        e.execute("track.new", &json!({"kind": "instrument", "format": "stereo"})).unwrap();
        e.session().tracks.last().unwrap().id
    }

    /// One MIDI note (pitch, start in quarter notes, length in quarters) on the track at 120 bpm.
    fn add_notes(e: &mut Engine, t: TrackId, notes: &[(u8, i64, i64)]) {
        let q = TICKS_PER_QUARTER;
        let mut seq = Sequence::default();
        for &(pitch, start, len) in notes {
            seq.notes.push(Note { pitch, velocity: 127, release_velocity: 64, channel: 0, start: start * q, length: len * q });
        }
        let s = e.session_mut();
        let cid = s.new_clip_id();
        crate::edit::place_clip(s, t, Clip::midi(cid, "notes", 0, 48_000 * 8, seq));
    }

    fn render(e: &Engine, secs: i64) -> Vec<Vec<f32>> {
        soundcraft_mix::render_range(e.session(), Range::new(0, 48_000 * secs), 512)
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0f32, |m, v| m.max(v.abs()))
    }

    fn crossings(x: &[f32]) -> usize {
        x.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count()
    }

    #[test]
    fn loads_a_sample_plays_it_and_undoes() {
        let d = dir("play");
        let wav = d.join("tone.wav");
        tone_wav(&wav, 440.0, 44_100, 2.0, 1);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        add_notes(&mut e, t, &[(60, 0, 1), (72, 2, 1)]);
        assert!(peak(&render(&e, 2)[0]) > 0.0, "the default synth plays the notes first");
        let r = e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy()})).unwrap();
        assert_eq!(r["frames"], 96_000, "resampled to the 48 kHz session: {r}");
        assert_eq!(r["sample_rate"], 48_000);
        assert_eq!(r["channels"], 1);
        assert_eq!(r["name"], "tone");
        let ins = e.session().track(t).unwrap().instrument.clone().unwrap();
        assert_eq!(ins.plugin, "sampler");
        assert_eq!(ins.sample.map(|s| s.0), r["source"].as_u64());
        let out = render(&e, 2);
        // Middle C plays the tone at its pitch for the first quarter (0.5 s), key 72 an octave up.
        let first = &out[0][2400..21_600];
        let second = &out[0][50_400..69_600];
        assert!(peak(first) > 0.05, "the sample plays");
        let (a, b) = (crossings(first), crossings(second));
        assert!((a as f32 - 176.0).abs() <= 2.0, "440 Hz over 0.4 s: {a}");
        assert!((b as f32 - 352.0).abs() <= 3.0, "an octave up: {b}");
        assert!(peak(&out[0][36_000..48_000]) < 1e-3, "released between the notes");
        e.execute("edit.undo", &json!({})).unwrap();
        let back = e.session().track(t).unwrap().instrument.clone().unwrap();
        assert_eq!(back.plugin, "subtractive_synth");
        assert!(back.sample.is_none());
        assert!(e.session().sources.is_empty(), "undo removes the source too");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn loads_dropped_bytes_as_one_undo_step() {
        let d = dir("bytes");
        let wav = d.join("tone.wav");
        tone_wav(&wav, 440.0, 48_000, 0.5, 1);
        let bytes = std::fs::read(&wav).unwrap();
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        let steps = e.undo_history().len();
        let r = crate::io::load_sampler_bytes(&mut e, t, "dropped.wav", &bytes).unwrap();
        assert_eq!(r["name"], "dropped");
        assert_eq!(r["frames"], 24_000);
        assert_eq!(e.undo_label(), Some("Load Sampler Sample"));
        assert_eq!(e.undo_history().len(), steps + 1);
        let src = e.session().sources.first().cloned().unwrap();
        assert!(src.unsaved, "written into Audio Files on the next save");
        assert!(e.undo());
        assert!(e.session().sources.is_empty());
        assert_eq!(e.session().track(t).unwrap().instrument.as_ref().map(|i| i.plugin.as_str()), Some("subtractive_synth"));
        assert!(crate::io::load_sampler_bytes(&mut e, t, "junk.wav", b"not audio").is_err());
        e.execute("track.new", &json!({"kind": "audio"})).unwrap();
        let audio = e.session().tracks.last().unwrap().id;
        assert!(crate::io::load_sampler_bytes(&mut e, audio, "tone.wav", &bytes).is_err(), "an audio track");
        assert!(e.session().sources.is_empty());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn loads_flac_and_aiff_too() {
        let d = dir("formats");
        let n = 4800;
        let tone: Vec<f32> = (0..n).map(|i| 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 96_000.0).sin()).collect();
        let buf = AudioBuffer { sample_rate: 96_000, channels: vec![tone.clone(), tone] };
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        for format in [EncodeFormat::Flac, EncodeFormat::Aiff] {
            let ext = format.extension();
            let path = d.join(format!("tone.{ext}"));
            let opts = EncodeOptions::new(format);
            std::fs::write(&path, craft_audio::encode(&buf, &opts).unwrap()).unwrap();
            let r = e.execute("mix.sampler_load", &json!({"track": t.0, "path": path.to_string_lossy()})).unwrap();
            assert_eq!(r["channels"], 2, "{ext}");
            assert_eq!(r["frames"], 2400, "{ext}: 96 kHz resampled to the 48 kHz session");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn instrument_params_reach_the_sampler() {
        let d = dir("params");
        let wav = d.join("tone.wav");
        tone_wav(&wav, 440.0, 48_000, 2.0, 2);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        add_notes(&mut e, t, &[(60, 0, 1)]);
        e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy(), "params": {"key_low": 61}})).unwrap();
        assert_eq!(peak(&render(&e, 1)[0]), 0.0, "key 60 is below the key range");
        e.execute("mix.instrument_param", &json!({"track": t.0, "param": "key_low", "value": 0})).unwrap();
        e.execute("mix.instrument_param", &json!({"track": t.0, "param": "root_note", "value": 48})).unwrap();
        let out = render(&e, 1);
        assert!((crossings(&out[0][2400..21_600]) as f32 - 352.0).abs() <= 3.0, "root note 48: key 60 plays an octave up");
        assert!(peak(&out[1]) > 0.05, "a stereo sample plays on both sides");
        assert!(e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy(), "params": {"nope": 1}})).is_err());
        assert!(e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy(), "params": {"root_note": "C3"}})).is_err());
        assert!(e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy(), "params": 3})).is_err());
        assert_eq!(e.session().sources.len(), 1, "rejected loads add nothing");
        // Reloading keeps the sampler's settings and swaps the sample.
        let r = e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy()})).unwrap();
        let ins = e.session().track(t).unwrap().instrument.clone().unwrap();
        assert_eq!(ins.params.get("root_note"), Some(&48.0));
        assert_eq!(ins.sample.map(|s| s.0), r["source"].as_u64());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn clear_silences_the_sampler() {
        let d = dir("clear");
        let wav = d.join("tone.wav");
        tone_wav(&wav, 440.0, 48_000, 1.0, 1);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        add_notes(&mut e, t, &[(60, 0, 1)]);
        e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy()})).unwrap();
        assert!(peak(&render(&e, 1)[0]) > 0.05);
        let r = e.execute("mix.sampler_clear", &json!({"track": t.0})).unwrap();
        assert!(r["cleared"].is_u64());
        assert_eq!(peak(&render(&e, 1)[0]), 0.0);
        e.execute("mix.instrument", &json!({"track": t.0, "plugin": "drum_synth"})).unwrap();
        assert!(e.execute("mix.sampler_clear", &json!({"track": t.0})).is_err(), "not a sampler");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_sampled_session_saves_and_reopens_with_its_sample() {
        let d = dir("save");
        let wav = d.join("pluck.wav");
        tone_wav(&wav, 330.0, 22_050, 1.0, 1);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        add_notes(&mut e, t, &[(64, 0, 1)]);
        e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy(), "params": {"root_note": 64, "loop_mode": 1}})).unwrap();
        let before = render(&e, 1);
        let path = d.join("song.scraft");
        e.execute("session.save_as", &json!({"path": path.to_string_lossy()})).unwrap();
        std::fs::remove_file(&wav).unwrap();
        let mut e2 = Engine::default();
        e2.execute("session.open", &json!({"path": path.to_string_lossy()})).unwrap();
        let ins = e2.session().track(t).unwrap().instrument.clone().unwrap();
        assert_eq!(ins.plugin, "sampler");
        assert_eq!(ins.params.get("loop_mode"), Some(&1.0));
        let after = render(&e2, 1);
        assert!(peak(&after[0]) > 0.05, "the saved copy in Audio Files plays");
        let diff = before[0].iter().zip(&after[0]).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(diff < 1e-5, "same audio after reopening: {diff}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn refuses_bad_input() {
        let d = dir("bad");
        let junk = d.join("junk.wav");
        std::fs::write(&junk, b"definitely not audio").unwrap();
        let empty = d.join("empty.wav");
        let opts = EncodeOptions::new(craft_audio::EncodeFormat::Wav).with_bit_depth(BitDepth::Int16);
        std::fs::write(&empty, craft_audio::encode(&AudioBuffer { sample_rate: 48_000, channels: vec![vec![]] }, &opts).unwrap()).unwrap();
        let wav = d.join("ok.wav");
        tone_wav(&wav, 440.0, 48_000, 0.1, 1);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        e.execute("track.new", &json!({"kind": "audio"})).unwrap();
        let audio = e.session().tracks.last().unwrap().id;
        let load = |e: &mut Engine, track: u64, path: &std::path::Path| {
            e.execute("mix.sampler_load", &json!({"track": track, "path": path.to_string_lossy()}))
        };
        assert!(load(&mut e, t.0, &junk).is_err(), "not audio");
        assert!(load(&mut e, t.0, &empty).is_err(), "no frames");
        assert!(load(&mut e, t.0, &d.join("missing.wav")).is_err(), "missing file");
        assert!(load(&mut e, audio.0, &wav).is_err(), "an audio track");
        assert!(load(&mut e, 999_999, &wav).is_err(), "no such track");
        assert!(e.execute("mix.sampler_load", &json!({"track": t.0})).is_err(), "no path");
        assert!(e.execute("mix.sampler_clear", &json!({"track": audio.0})).is_err());
        assert!(e.session().sources.is_empty());
        assert_eq!(e.session().track(t).unwrap().instrument.as_ref().map(|i| i.plugin.as_str()), Some("subtractive_synth"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn missing_media_plays_silence() {
        let d = dir("missing");
        let wav = d.join("tone.wav");
        tone_wav(&wav, 440.0, 48_000, 1.0, 1);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        add_notes(&mut e, t, &[(60, 0, 1)]);
        let r = e.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy()})).unwrap();
        let src = soundcraft_model::SourceId(r["source"].as_u64().unwrap());
        e.session_mut().pool.remove(src);
        assert_eq!(peak(&render(&e, 1)[0]), 0.0);
        let _ = std::fs::remove_dir_all(d);
    }

    /// Frequency from upward zero crossings over `x` (48 kHz).
    fn freq(x: &[f32]) -> f32 {
        let ups: Vec<usize> = x.windows(2).enumerate().filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0).map(|(i, _)| i).collect();
        let (Some(a), Some(b)) = (ups.first(), ups.last()) else { return 0.0 };
        (ups.len() - 1) as f32 * 48_000.0 / (b - a) as f32
    }

    /// A two-recording instrument: a 400 Hz tone recorded at C4 for the low keys, a 600 Hz tone
    /// at C5 (stereo, another rate) for the high ones, in a sub-folder like real libraries.
    fn two_tone_sfz(d: &std::path::Path) -> PathBuf {
        std::fs::create_dir_all(d.join("Samples")).unwrap();
        tone_wav(&d.join("Samples/low c4.wav"), 400.0, 44_100, 1.5, 1);
        tone_wav(&d.join("Samples/high.wav"), 600.0, 48_000, 1.5, 2);
        let sfz = d.join("Two Tones.sfz");
        std::fs::write(
            &sfz,
            "// generated for a test\n<control> default_path=Samples/\n<global> ampeg_release=0.05\n\
             <region> sample=low c4.wav lokey=0 hikey=65 pitch_keycenter=c4\n\
             <region> sample=high.wav lokey=66 hikey=127 pitch_keycenter=72 volume=-6\n\
             <region> sample=high.wav trigger=release\n",
        )
        .unwrap();
        sfz
    }

    #[test]
    fn a_multi_sampled_instrument_plays_each_recording_on_its_keys() {
        let d = dir("sfz");
        let sfz = two_tone_sfz(&d);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        add_notes(&mut e, t, &[(60, 0, 1), (72, 2, 1), (65, 4, 1)]);
        let r = e.execute("mix.sampler_load_sfz", &json!({"track": t.0, "path": sfz.to_string_lossy()})).unwrap();
        assert_eq!(r["zones"], 2, "{r}");
        assert_eq!(r["recordings"], 2, "{r}");
        assert_eq!(r["channels"], 2, "stereo when any recording is");
        assert_eq!(
            r["skipped"].as_object().map(|m| m.values().filter_map(serde_json::Value::as_u64).sum::<u64>()),
            Some(1),
            "the release region: {r}"
        );
        let ins = e.session().track(t).unwrap().instrument.clone().unwrap();
        assert_eq!(ins.plugin, "sampler");
        assert!(ins.state.is_some(), "the zone map is stored on the instrument");
        assert_eq!(ins.params.get("release"), Some(&50.0), "the instrument's envelope");
        let out = render(&e, 3);
        let (c4, c5, f4) = (&out[0][2_400..21_600], &out[0][50_400..69_600], &out[0][98_400..117_600]);
        assert!((freq(c4) - 400.0).abs() < 3.0, "C4 plays the low recording at its pitch: {}", freq(c4));
        assert!((freq(c5) - 600.0).abs() < 4.0, "C5 plays the high recording: {}", freq(c5));
        let want = 400.0 * 2f32.powf(5.0 / 12.0);
        assert!((freq(f4) - want).abs() < 4.0, "F4 is the low recording transposed: {}", freq(f4));
        assert!(peak(c5) < peak(c4), "the high region's volume=-6 applies");
        // One undo step takes the whole instrument back off.
        e.execute("edit.undo", &json!({})).unwrap();
        assert!(e.session().track(t).unwrap().instrument.as_ref().is_some_and(|i| i.plugin != "sampler" && i.state.is_none()));
        assert!(e.session().sources.is_empty());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn a_multi_sampled_session_saves_and_reopens_without_the_library() {
        let d = dir("sfz-save");
        let sfz = two_tone_sfz(&d);
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        add_notes(&mut e, t, &[(60, 0, 1), (72, 1, 1)]);
        e.execute("mix.sampler_load_sfz", &json!({"track": t.0, "path": sfz.to_string_lossy()})).unwrap();
        let before = render(&e, 2);
        let song = d.join("song").join("song.scraft");
        std::fs::create_dir_all(song.parent().unwrap()).unwrap();
        e.execute("session.save_as", &json!({"path": song.to_string_lossy()})).unwrap();
        std::fs::remove_dir_all(d.join("Samples")).unwrap();
        let mut e2 = Engine::default();
        e2.execute("session.open", &json!({"path": song.to_string_lossy()})).unwrap();
        let after = render(&e2, 2);
        let diff = before[0].iter().zip(&after[0]).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(peak(&after[0]) > 0.05 && diff < 1e-4, "the same instrument after reopening: {diff}");
        // Loading a single sample afterwards plays it on every key, without the old zones.
        let wav = d.join("one.wav");
        tone_wav(&wav, 500.0, 48_000, 1.0, 1);
        e2.execute("mix.sampler_load", &json!({"track": t.0, "path": wav.to_string_lossy()})).unwrap();
        assert!(e2.session().track(t).unwrap().instrument.as_ref().is_some_and(|i| i.state.is_none()));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn an_instrument_file_with_nothing_playable_is_refused() {
        let d = dir("sfz-bad");
        let sfz = d.join("bad.sfz");
        std::fs::write(&sfz, "<region> sample=*sine\n<region> sample=gone.wav trigger=release\n").unwrap();
        let mut e = Engine::default();
        let t = instrument_track(&mut e);
        let err = e.execute("mix.sampler_load_sfz", &json!({"track": t.0, "path": sfz.to_string_lossy()})).unwrap_err().to_string();
        assert!(err.contains("no region the sampler can play"), "{err}");
        std::fs::write(&sfz, "<region> sample=missing.wav\n").unwrap();
        assert!(e.execute("mix.sampler_load_sfz", &json!({"track": t.0, "path": sfz.to_string_lossy()})).is_err(), "a missing recording");
        assert!(e.session().sources.is_empty(), "nothing changed");
        let _ = std::fs::remove_dir_all(d);
    }
}
