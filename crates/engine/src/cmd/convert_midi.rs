//! Clip › Convert to MIDI: transcribes audio clips into MIDI clips on a new instrument track under
//! each source track, lined up with the audio, with an instrument that suits the part.
use super::{CommandSpec, bad, bool_or, clip_ids_param, i64_or, str_param};

use crate::{Engine, Result, cmd};
use serde_json::{Value, json};
use soundcraft_dsp::transcribe::{self, Part};
use soundcraft_midi::{Note, Sequence, ops::QuantizeOptions};
use soundcraft_model::{ChannelFormat, Clip, ClipId, Insert, TrackId, TrackKind};
use soundcraft_time::TICKS_PER_QUARTER;

const ID: &str = "clip.convert_to_midi";

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "clip.convert_to_midi",
        "Convert to MIDI",
        ["Clip"],
        None,
        "{clips?, part?: auto|melody|bass|drums, quantize?: 0 (off)|4|8|16|32, instrument?: built-in instrument id or path to an .sfz file, mute_source?: false} — transcribes the audio clips (default: the selected ones) into MIDI clips at the same times on a new instrument track under each source track. `auto` picks the part from the track's name, else from the sound; melody and bass are one note at a time, drums are kick 36, snare 38 and closed hi-hat 42. The instrument defaults to the Drum Synth for drums and the Subtractive Synth otherwise. Returns {tracks: [{source, track, part, clips, notes}]}",
        has_audio_clip,
        convert
    )]
}

fn has_audio_clip(e: &Engine) -> std::result::Result<(), String> {
    let s = e.session();
    if clip_ids_param(e, &json!({})).iter().any(|id| s.find_clip(*id).is_some_and(|(_, c)| c.is_audio())) {
        Ok(())
    } else {
        Err("select audio clips first".into())
    }
}

/// The part a track's name names, if any.
fn part_from_name(name: &str) -> Option<Part> {
    let n = name.to_lowercase();
    if ["drum", "kick", "snare", "hat", "perc", "beat", "kit"].iter().any(|w| n.contains(w)) {
        Some(Part::Drums)
    } else if n.contains("bass") {
        Some(Part::Bass)
    } else {
        None
    }
}

enum Instrument {
    Plugin(String),
    Sfz(String),
}

fn instrument_param(p: &Value) -> Result<Option<Instrument>> {
    let Some(v) = p.get("instrument") else { return Ok(None) };
    let v = v.as_str().ok_or_else(|| bad(ID, "`instrument` must be an instrument id or a path to an .sfz file"))?;
    if v.to_ascii_lowercase().ends_with(".sfz") {
        return Ok(Some(Instrument::Sfz(v.to_string())));
    }
    let info = super::clap::plugin_info(v).ok_or_else(|| bad(ID, format!("unknown instrument `{v}`")))?;
    if !info.is_instrument {
        return Err(bad(ID, format!("`{v}` is not an instrument")));
    }
    Ok(Some(Instrument::Plugin(info.id.to_string())))
}

/// One source track's clips and what they become.
struct Plan {
    source: TrackId,
    part: Part,
    clips: Vec<(Clip, Vec<Note>)>,
}

fn convert(e: &mut Engine, p: &Value) -> Result<Value> {
    let part = match str_param(p, "part").unwrap_or("auto") {
        "auto" => None,
        id => Some(Part::from_id(id).ok_or_else(|| bad(ID, format!("unknown part `{id}` (auto, melody, bass or drums)")))?),
    };
    let quantize = i64_or(p, "quantize", 0);
    if ![0, 4, 8, 16, 32].contains(&quantize) {
        return Err(bad(ID, "`quantize` must be 0 (off), 4, 8, 16 or 32"));
    }
    let instrument = instrument_param(p)?;
    let mute = bool_or(p, "mute_source", false);

    // The audio clips, grouped by track in track order.
    let s = e.session();
    let ids: Vec<ClipId> = clip_ids_param(e, p);
    let mut plans: Vec<Plan> = Vec::new();
    for t in &s.tracks {
        let clips: Vec<Clip> = t.clips().iter().filter(|c| ids.contains(&c.id) && c.is_audio()).cloned().collect();
        if clips.is_empty() {
            continue;
        }
        let channels = t.channels().max(1);
        for c in &clips {
            crate::io::refuse_longer(s, ID, &c.name, "convert", c.length, crate::io::render_limit(channels))?;
        }
        plans.push(Plan { source: t.id, part: part.or_else(|| part_from_name(&t.name)).unwrap_or(Part::Melody), clips: Vec::new() });
        let Some(plan) = plans.last_mut() else { continue };
        let guess = part.is_none() && part_from_name(&t.name).is_none();
        for (i, c) in clips.into_iter().enumerate() {
            let audio = mono(&soundcraft_mix::render_clips(s, t.id, c.range()));
            if guess && i == 0 {
                plan.part = transcribe::guess_part(&audio, s.sample_rate.as_f64() as f32);
            }
            let notes = notes_for(e, &c, &audio, plan.part, quantize);
            plan.clips.push((c, notes));
        }
    }
    if plans.is_empty() {
        return Err(bad(ID, "select audio clips first"));
    }
    let total: usize = plans.iter().flat_map(|p| &p.clips).map(|(_, n)| n.len()).sum();
    if total == 0 {
        return Err(bad(ID, "no notes were found in the selected audio"));
    }

    let mut out = Vec::new();
    let mut created = Vec::new();
    for plan in plans {
        let notes: usize = plan.clips.iter().map(|(_, n)| n.len()).sum();
        if notes == 0 {
            continue;
        }
        let s = e.session_mut();
        let base = s.track(plan.source).map(|t| t.name.clone()).unwrap_or_default();
        let track = s.add_track(TrackKind::Instrument, ChannelFormat::Stereo, Some(&format!("{base} MIDI")));
        crate::no_input::assign_first_input(s, track);
        // Right under the source.
        if let (Some(from), Some(to)) = (s.track_index(track), s.track_index(plan.source)) {
            let t = s.tracks.remove(from);
            s.tracks.insert((to + 1).min(s.tracks.len()), t);
        }
        let plugin = match &instrument {
            Some(Instrument::Plugin(id)) => id.clone(),
            _ if plan.part == Part::Drums => "drum_synth".into(),
            _ => "subtractive_synth".into(),
        };
        if let Some(t) = s.track_mut(track) {
            t.instrument = Some(Insert::new(plugin));
        }
        let mut clips = Vec::new();
        for (c, notes) in plan.clips {
            if notes.is_empty() {
                continue;
            }
            let s = e.session_mut();
            let id = s.new_clip_id();
            let mut seq = Sequence { notes, ..Sequence::default() };
            seq.sort();
            crate::edit::place_clip(s, track, Clip::midi(id, format!("{} MIDI", c.name), c.start, c.length, seq));
            if mute && let Some(src) = s.find_clip_mut(c.id) {
                src.muted = true;
            }
            clips.push(id);
        }
        if let Some(Instrument::Sfz(path)) = &instrument {
            super::sampler::load_sfz(e, &json!({"track": track.0, "path": path}))?;
        }
        out.push(json!({"source": plan.source, "track": track, "part": plan.part.id(), "clips": clips, "notes": notes}));
        created.push(track);
    }
    e.session_mut().edit.selected_tracks = created;
    Ok(json!({"tracks": out}))
}

/// Channels averaged into one.
fn mono(audio: &[Vec<f32>]) -> Vec<f32> {
    let n = audio.first().map_or(0, Vec::len);
    let k = audio.len().max(1) as f32;
    (0..n).map(|i| audio.iter().map(|c| c.get(i).copied().unwrap_or(0.0)).sum::<f32>() / k).collect()
}

/// The clip's notes in ticks from the clip's start, quantized on the session's grid when asked.
fn notes_for(e: &Engine, c: &Clip, audio: &[f32], part: Part, quantize: i64) -> Vec<Note> {
    let s = e.session();
    let sr = s.sample_rate;
    let base = s.tempo.samples_to_ticks(c.start, sr);
    let end = s.tempo.samples_to_ticks(c.start + c.length, sr) - base;
    let mut notes: Vec<Note> = transcribe::transcribe(audio, sr.as_f64() as f32, part)
        .iter()
        .map(|d| {
            let a = s.tempo.samples_to_ticks(c.start + d.start as i64, sr);
            let b = s.tempo.samples_to_ticks(c.start + d.end as i64, sr);
            // Absolute ticks until quantized, so the grid is the session's, not the clip's.
            Note { pitch: d.pitch, velocity: d.velocity, release_velocity: 64, channel: 0, start: a, length: (b - a).max(1) }
        })
        .collect();
    if quantize > 0 {
        let opts = QuantizeOptions { grid_ticks: TICKS_PER_QUARTER * 4 / quantize, ..QuantizeOptions::default() };
        soundcraft_midi::ops::quantize(&mut notes, &opts);
    }
    for n in &mut notes {
        n.start -= base;
    }
    // Nothing before the clip or past its end.
    notes.retain(|n| n.start >= 0 && n.start < end.max(1));
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_audio::AudioBuffer;
    use soundcraft_model::{ClipContent, FileFormat};
    use std::f32::consts::TAU;

    const SR: f32 = 48_000.0;

    fn rich(hz: f32, secs: f32) -> Vec<f32> {
        (0..(secs * SR) as usize).map(|i| (1..=6).map(|h| (i as f32 * hz * h as f32 * TAU / SR).sin() / h as f32).sum::<f32>() * 0.3).collect()
    }

    /// An audio track named `name` holding `audio` in one clip at `at`.
    fn audio_clip(e: &mut Engine, name: &str, audio: Vec<f32>, at: i64) -> (TrackId, ClipId) {
        let frames = audio.len() as i64;
        let s = e.session_mut();
        let src = crate::io::add_source(s, name, AudioBuffer { sample_rate: 48_000, channels: vec![audio] }, None, FileFormat::Wav);
        let t = s.add_track(TrackKind::Audio, ChannelFormat::Mono, Some(name));
        let cid = s.new_clip_id();
        crate::edit::place_clip(s, t, Clip::audio(cid, name, src, 0, at, frames));
        (t, cid)
    }

    fn midi_of(e: &Engine, track: TrackId) -> Vec<(i64, i64, Vec<u8>)> {
        let s = e.session();
        s.track(track)
            .map(|t| {
                t.clips()
                    .iter()
                    .filter_map(|c| match &c.content {
                        ClipContent::Midi { sequence } => Some((c.start, c.length, sequence.notes.iter().map(|n| n.pitch).collect())),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn melody() -> Vec<f32> {
        let mut a = rich(261.63, 0.3);
        a.extend(rich(329.63, 0.3));
        a.extend(rich(392.0, 0.3));
        a
    }

    #[test]
    fn a_melody_clip_becomes_a_midi_clip_under_it_and_undo_removes_it() {
        let mut e = Engine::default();
        let (src, clip) = audio_clip(&mut e, "Lead", melody(), 48_000);
        let before = e.session().tracks.len();
        let r = e.execute(ID, &json!({"clips": [clip.0]})).unwrap();
        let row = &r["tracks"][0];
        assert_eq!(row["part"], "melody", "{r}");
        let track = TrackId(row["track"].as_u64().unwrap());
        let s = e.session();
        assert_eq!(s.track_index(track), s.track_index(src).map(|i| i + 1), "the new track sits under its source");
        assert_eq!(s.track(track).and_then(|t| t.instrument.as_ref()).map(|i| i.plugin.as_str()), Some("subtractive_synth"));
        let audio = s.find_clip(clip).map(|(_, c)| (c.start, c.length)).unwrap();
        let midi = midi_of(&e, track);
        assert_eq!(midi.len(), 1);
        let (start, length, pitches) = &midi[0];
        assert_eq!((*start, *length), audio, "the MIDI clip lines up with the audio");
        assert_eq!(pitches, &vec![60, 64, 67]);
        e.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(e.session().tracks.len(), before);
        assert!(e.session().track(track).is_none());
    }

    #[test]
    fn the_part_follows_the_track_name_and_picks_the_instrument() {
        let mut e = Engine::default();
        let (_, clip) = audio_clip(&mut e, "Drums", melody(), 0);
        let r = e.execute(ID, &json!({"clips": [clip.0]})).unwrap();
        assert_eq!(r["tracks"][0]["part"], "drums");
        let track = TrackId(r["tracks"][0]["track"].as_u64().unwrap());
        assert_eq!(e.session().track(track).and_then(|t| t.instrument.as_ref()).map(|i| i.plugin.as_str()), Some("drum_synth"));
    }

    #[test]
    fn quantize_moves_starts_onto_the_grid() {
        let mut e = Engine::default();
        // Off the grid: 37 ms into the session.
        let (_, clip) = audio_clip(&mut e, "Lead", melody(), 1_776);
        let r = e.execute(ID, &json!({"clips": [clip.0], "quantize": 16})).unwrap();
        let track = TrackId(r["tracks"][0]["track"].as_u64().unwrap());
        let s = e.session();
        let c = s.track(track).unwrap().clips()[0].clone();
        let base = s.tempo.samples_to_ticks(c.start, s.sample_rate);
        let ClipContent::Midi { sequence } = c.content else { panic!("expected MIDI") };
        let grid = TICKS_PER_QUARTER / 4;
        assert!(!sequence.notes.is_empty());
        assert!(sequence.notes.iter().all(|n| (n.start + base) % grid == 0), "{:?}", sequence.notes);
    }

    #[test]
    fn mute_source_mutes_the_audio_clip() {
        let mut e = Engine::default();
        let (_, clip) = audio_clip(&mut e, "Lead", melody(), 0);
        e.execute(ID, &json!({"clips": [clip.0], "mute_source": true})).unwrap();
        assert!(e.session().find_clip(clip).is_some_and(|(_, c)| c.muted));
    }

    #[test]
    fn refusals_change_nothing() {
        let mut e = Engine::default();
        let (_, quiet) = audio_clip(&mut e, "Room", vec![0.0; 48_000], 0);
        let (_, clip) = audio_clip(&mut e, "Lead", melody(), 0);
        let tracks = e.session().tracks.len();
        for p in [
            json!({"clips": [quiet.0]}),
            json!({"clips": [clip.0], "part": "choir"}),
            json!({"clips": [clip.0], "quantize": 12}),
            json!({"clips": [clip.0], "instrument": "eq_1band"}),
            json!({"clips": [clip.0], "instrument": "/nowhere/missing.sfz"}),
        ] {
            assert!(e.execute(ID, &p).is_err(), "{p} should be refused");
            assert_eq!(e.session().tracks.len(), tracks, "{p} left a track behind");
        }
        let m = e.session_mut().add_track(TrackKind::Midi, ChannelFormat::Mono, None);
        let r = e.execute("midi.new_clip", &json!({"track": m.0})).unwrap();
        assert!(e.execute(ID, &json!({"clips": [r["clip"]]})).is_err(), "a MIDI clip is not audio");
    }
}
