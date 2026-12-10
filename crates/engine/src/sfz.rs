//! Reads SFZ instrument files: the open, plain-text format most free multi-sampled instruments
//! ship in. An SFZ file lists regions (`<region>`), each a recording and the keys and velocities
//! that play it, with shared settings in `<control>`, `<global>`, `<master>` and `<group>`
//! headers that the regions under them inherit.
//!
//! This reader covers what the built-in Sampler can play (see [`crate::cmd::sampler`]):
//! `sample`, `default_path`, key ranges (`key`, `lokey`, `hikey`, `pitch_keycenter`, note names
//! such as `c#4`), velocity ranges, `tune`, `transpose`, `volume`, `amplitude`, `offset`, `end`,
//! `loop_mode` with `loop_start`/`loop_end`, the amplitude envelope (`ampeg_attack`, `ampeg_decay`,
//! `ampeg_sustain`, `ampeg_release`, taken from the first region), `#define` and `#include`.
//! Regions it can't play the way the file means are left out and counted by reason, so the
//! caller can say what is missing instead of playing it wrong: release triggers, round robins
//! after the first, key switches other than the default, and built-in generators (`*sine`).

use std::collections::BTreeMap;

/// One playable region.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    /// The recording, relative to the SFZ file's folder, with `/` separators.
    pub sample: String,
    pub key_low: u8,
    pub key_high: u8,
    pub root: f32,
    pub vel_low: u8,
    pub vel_high: u8,
    /// `tune` plus `transpose`, in cents.
    pub tune_cents: f32,
    pub gain_db: f32,
    /// First frame to play, at the recording's own rate.
    pub offset: u64,
    /// Last frame to play (inclusive), at the recording's own rate.
    pub end: Option<u64>,
    /// Loop points (inclusive end), at the recording's own rate, when the region loops.
    pub loop_frames: Option<(u64, u64)>,
    /// `loop_mode=loop_continuous` or `loop_sustain` without loop points: the points would come
    /// from the recording's own loop markers, which are not read, so the region plays unlooped.
    pub loop_unknown: bool,
    pub one_shot: bool,
}

/// The amplitude envelope, in the Sampler's units (milliseconds; sustain in percent).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Envelope {
    pub attack_ms: Option<f32>,
    pub decay_ms: Option<f32>,
    pub sustain_pct: Option<f32>,
    pub release_ms: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Instrument {
    pub regions: Vec<Region>,
    /// Regions left out, by reason.
    pub skipped: BTreeMap<String, usize>,
    pub envelope: Envelope,
}

/// Includes nested deeper than this are refused (a file that includes itself).
const MAX_INCLUDE_DEPTH: usize = 8;
/// More regions than any real instrument has.
const MAX_REGIONS: usize = 16_384;
/// Largest SFZ text accepted, after includes.
const MAX_TEXT: usize = 16 << 20;

/// Parses SFZ `text`. `include` returns the text of an `#include`d file, named as written
/// (relative to the main file's folder). The text is hostile input: errors, never panics.
pub fn parse(text: &str, include: &dyn Fn(&str) -> Result<String, String>) -> Result<Instrument, String> {
    let mut defines = BTreeMap::new();
    let text = expand(text, include, &mut defines, 0)?;
    let text = strip_comments(&text);
    let mut out = Instrument::default();
    let mut control: BTreeMap<String, String> = BTreeMap::new();
    let mut global: BTreeMap<String, String> = BTreeMap::new();
    let mut master: BTreeMap<String, String> = BTreeMap::new();
    let mut group: BTreeMap<String, String> = BTreeMap::new();
    let mut header = String::new();
    let mut region: Option<BTreeMap<String, String>> = None;
    let mut envelope_from_first = true;

    for item in tokens(&text) {
        match item {
            Token::Header(h) => {
                finish(region.take(), &mut out, [&control, &global, &master, &group], &mut envelope_from_first)?;
                header = h.to_ascii_lowercase();
                match header.as_str() {
                    "control" => control.clear(),
                    "global" => {
                        global.clear();
                        master.clear();
                        group.clear();
                    }
                    "master" => {
                        master.clear();
                        group.clear();
                    }
                    "group" => group.clear(),
                    "region" => region = Some(BTreeMap::new()),
                    // <curve>, <effect>, <midi>, <sample> (embedded data): not played.
                    _ => {}
                }
            }
            Token::Opcode(k, v) => {
                let k = k.to_ascii_lowercase();
                // Common aliases from older files.
                let k = match k.as_str() {
                    "loopstart" => "loop_start".to_string(),
                    "loopend" => "loop_end".to_string(),
                    "loopmode" => "loop_mode".to_string(),
                    _ => k,
                };
                let target = match header.as_str() {
                    "control" => &mut control,
                    "global" => &mut global,
                    "master" => &mut master,
                    "group" => &mut group,
                    "region" => region.get_or_insert_with(BTreeMap::new),
                    _ => continue,
                };
                target.insert(k, v);
            }
        }
    }
    finish(region.take(), &mut out, [&control, &global, &master, &group], &mut envelope_from_first)?;
    Ok(out)
}

/// Adds the region just read (its own opcodes in `own`, over those of the headers above it) to
/// `out`, or counts why it is left out.
fn finish(
    own: Option<BTreeMap<String, String>>,
    out: &mut Instrument,
    above: [&BTreeMap<String, String>; 4],
    envelope_from_first: &mut bool,
) -> Result<(), String> {
    let Some(own) = own else { return Ok(()) };
    if out.regions.len() >= MAX_REGIONS {
        return Err(format!("more than {MAX_REGIONS} regions"));
    }
    let mut all = BTreeMap::new();
    for m in above.into_iter().chain([&own]) {
        all.extend(m.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    match region_from(&all) {
        Ok((r, env)) => {
            if std::mem::take(envelope_from_first) {
                out.envelope = env;
            }
            out.regions.push(r);
        }
        Err(Skip(reason)) => *out.skipped.entry(reason.to_string()).or_default() += 1,
    }
    Ok(())
}

/// Why a region is left out.
struct Skip(&'static str);

fn region_from(o: &BTreeMap<String, String>) -> Result<(Region, Envelope), Skip> {
    let get = |k: &str| o.get(k).map(String::as_str);
    let num = |k: &str| get(k).and_then(|v| v.parse::<f64>().ok()).filter(|x| x.is_finite());
    let sample = get("sample").ok_or(Skip("no sample"))?;
    if sample.starts_with('*') {
        return Err(Skip("built-in generator (*sine, *noise...)"));
    }
    if let Some(t) = get("trigger")
        && !t.eq_ignore_ascii_case("attack")
    {
        return Err(Skip("release or legato trigger"));
    }
    if num("seq_position").is_some_and(|p| p > 1.0) || num("lorand").is_some_and(|r| r > 0.0) {
        return Err(Skip("round robin after the first"));
    }
    if let (Some(last), Some(default)) = (get("sw_last").and_then(note), get("sw_default").and_then(note))
        && last != default
    {
        return Err(Skip("key switch other than the default"));
    }
    let octave = num("octave_offset").unwrap_or(0.0).clamp(-10.0, 10.0) as i32;
    let shift = num("note_offset").unwrap_or(0.0).clamp(-127.0, 127.0) as i32 + 12 * octave;
    let key = |k: &str| get(k).and_then(note).map(|n| (n + shift).clamp(0, 127) as u8);
    let (mut lo, mut hi, mut root) = (key("lokey").unwrap_or(0), key("hikey").unwrap_or(127), key("pitch_keycenter").map(f32::from));
    if let Some(k) = key("key") {
        (lo, hi) = (k, k);
        root = root.or(Some(f32::from(k)));
    }
    if lo > hi {
        return Err(Skip("empty key range"));
    }
    let vel = |k: &str, d: u8| num(k).map_or(d, |v| v.round().clamp(1.0, 127.0) as u8);
    let (vlo, vhi) = (vel("lovel", 1), vel("hivel", 127));
    if vlo > vhi {
        return Err(Skip("empty velocity range"));
    }
    let frame = |k: &str| num(k).filter(|x| *x >= 0.0).map(|x| x.min(1.0e12) as u64);
    let end = match num("end") {
        Some(e) if e < 0.0 => return Err(Skip("silenced (end=-1)")),
        Some(e) => Some(e.min(1.0e12) as u64),
        None => None,
    };
    let mode = get("loop_mode").unwrap_or("").to_ascii_lowercase();
    let looped = mode == "loop_continuous" || mode == "loop_sustain";
    let loop_frames = match (looped, frame("loop_start"), frame("loop_end")) {
        (true, Some(a), Some(b)) if a < b => Some((a, b)),
        _ => None,
    };
    let mut gain_db = num("volume").unwrap_or(0.0).clamp(-144.0, 24.0);
    if let Some(a) = num("amplitude") {
        gain_db += 20.0 * (a.clamp(0.0001, 100.0) / 100.0).log10();
    }
    let tune = num("tune").unwrap_or(0.0).clamp(-9600.0, 9600.0) + 100.0 * num("transpose").unwrap_or(0.0).clamp(-127.0, 127.0);
    let ms = |k: &str| num(k).map(|s| (s * 1000.0).clamp(0.0, 100_000.0) as f32);
    let envelope = Envelope {
        attack_ms: ms("ampeg_attack"),
        decay_ms: ms("ampeg_decay"),
        sustain_pct: num("ampeg_sustain").map(|s| s.clamp(0.0, 100.0) as f32),
        release_ms: ms("ampeg_release"),
    };
    let region = Region {
        sample: format!("{}{}", get("default_path").unwrap_or(""), sample).replace('\\', "/"),
        key_low: lo,
        key_high: hi,
        root: root.unwrap_or(60.0),
        vel_low: vlo,
        vel_high: vhi,
        tune_cents: tune as f32,
        gain_db: gain_db as f32,
        offset: frame("offset").unwrap_or(0),
        end,
        loop_frames,
        loop_unknown: looped && loop_frames.is_none(),
        one_shot: mode == "one_shot",
    };
    Ok((region, envelope))
}

/// A MIDI note number or an SFZ note name (`c4` = 60, `c#4`, `db4`, `C-1` = 0).
fn note(v: &str) -> Option<i32> {
    let v = v.trim();
    if let Ok(n) = v.parse::<i32>() {
        return (-128..=255).contains(&n).then_some(n);
    }
    let mut chars = v.chars();
    let pc = match chars.next()?.to_ascii_lowercase() {
        'c' => 0,
        'd' => 2,
        'e' => 4,
        'f' => 5,
        'g' => 7,
        'a' => 9,
        'b' => 11,
        _ => return None,
    };
    let rest: String = chars.collect();
    let (acc, oct) = if let Some(r) = rest.strip_prefix('#') {
        (1, r)
    } else if let Some(r) = rest.strip_prefix('b') {
        (-1, r)
    } else {
        (0, rest.as_str())
    };
    let oct: i32 = oct.parse().ok().filter(|o| (-1..=9).contains(o))?;
    Some((oct + 1) * 12 + pc + acc)
}

enum Token {
    Header(String),
    Opcode(String, String),
}

/// Headers and `key=value` opcodes in order. A value runs to the end of its line or to the next
/// opcode or header on the line, so sample names may contain spaces.
fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    for line in text.lines() {
        let b = line.as_bytes();
        let mut i = 0;
        // (key start, key end, value start) of the opcode being read.
        let mut open: Option<(usize, usize, usize)> = None;
        let close = |open: &mut Option<(usize, usize, usize)>, end: usize, out: &mut Vec<Token>| {
            if let Some((ks, ke, vs)) = open.take() {
                let value = line.get(vs..end).unwrap_or("").trim();
                out.push(Token::Opcode(line.get(ks..ke).unwrap_or("").to_string(), value.to_string()));
            }
        };
        while i < b.len() {
            let at_word = i == 0 || b.get(i - 1).is_some_and(|c| c.is_ascii_whitespace() || *c == b'>');
            if b.get(i) == Some(&b'<')
                && let Some(len) = line.get(i + 1..).and_then(|r| r.find('>'))
            {
                close(&mut open, i, &mut out);
                out.push(Token::Header(line.get(i + 1..i + 1 + len).unwrap_or("").trim().to_string()));
                i += len + 2;
                continue;
            }
            if at_word && b.get(i).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                let mut j = i;
                while b.get(j).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') {
                    j += 1;
                }
                if b.get(j) == Some(&b'=') {
                    close(&mut open, i, &mut out);
                    open = Some((i, j, j + 1));
                    i = j + 1;
                    continue;
                }
                i = j;
                continue;
            }
            i += 1;
        }
        close(&mut open, line.len(), &mut out);
    }
    out
}

/// Removes `// line` and `/* block */` comments.
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let line = rest.find("//");
        let block = rest.find("/*");
        match (line, block) {
            (Some(l), b) if b.is_none_or(|b| l < b) => {
                out.push_str(rest.get(..l).unwrap_or(""));
                rest = rest.get(l..).and_then(|r| r.find('\n').map(|n| r.get(n..).unwrap_or(""))).unwrap_or("");
            }
            (_, Some(b)) => {
                out.push_str(rest.get(..b).unwrap_or(""));
                out.push(' ');
                rest = rest.get(b + 2..).and_then(|r| r.find("*/").map(|e| r.get(e + 2..).unwrap_or(""))).unwrap_or("");
            }
            _ => {
                out.push_str(rest);
                rest = "";
            }
        }
    }
    out
}

/// Applies `#define $NAME value` and `#include "file"` (in order, as the file reads).
fn expand(
    text: &str,
    include: &dyn Fn(&str) -> Result<String, String>,
    defines: &mut BTreeMap<String, String>,
    depth: usize,
) -> Result<String, String> {
    if depth > MAX_INCLUDE_DEPTH {
        return Err("includes nest too deep (a file includes itself?)".into());
    }
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("#define") {
            let mut parts = rest.split_whitespace();
            if let (Some(name), Some(value)) = (parts.next(), parts.next())
                && name.starts_with('$')
            {
                defines.insert(name.to_string(), value.to_string());
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("#include") {
            let name = rest.trim().trim_matches('"').replace('\\', "/");
            let inner = include(&name).map_err(|e| format!("#include \"{name}\": {e}"))?;
            out.push_str(&expand(&inner, include, defines, depth + 1)?);
        } else {
            // Longest names first, so `$VEL10` isn't read as `$VEL` followed by `10`.
            let mut line = line.to_string();
            for (name, value) in defines.iter().rev() {
                if line.contains(name.as_str()) {
                    line = line.replace(name.as_str(), value);
                }
            }
            out.push_str(&line);
        }
        out.push('\n');
        if out.len() > MAX_TEXT {
            return Err("the instrument file is too large".into());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_include(_: &str) -> Result<String, String> {
        Err("no includes here".into())
    }

    #[test]
    fn regions_inherit_from_their_headers_and_note_names_read() {
        let text = "\
<control> default_path=Samples/ // a comment
<global> ampeg_release=0.5 volume=-6
<group> lovel=1 hivel=63 loop_mode=loop_continuous loop_start=100 loop_end=900
<region> sample=Piano C4 soft.wav lokey=b3 hikey=c#4 pitch_keycenter=c4
<region> sample=piano_e4.wav key=64 volume=-3 tune=10 transpose=-1
/* a block
   comment */
<group> lovel=64
<region> sample=loud.flac lokey=0 hikey=127 pitch_keycenter=60 trigger=attack";
        let inst = parse(text, &no_include).unwrap();
        assert_eq!(inst.regions.len(), 3, "{:?}", inst.skipped);
        let a = &inst.regions[0];
        assert_eq!(a.sample, "Samples/Piano C4 soft.wav", "names keep their spaces, under default_path");
        assert_eq!((a.key_low, a.key_high, a.root), (59, 61, 60.0));
        assert_eq!((a.vel_low, a.vel_high), (1, 63));
        assert_eq!(a.loop_frames, Some((100, 900)));
        assert_eq!(a.gain_db, -6.0, "the global volume");
        let b = &inst.regions[1];
        assert_eq!((b.key_low, b.key_high, b.root), (64, 64, 64.0), "key= sets the range and the root");
        assert_eq!(b.gain_db, -3.0, "the region overrides the global");
        assert_eq!(b.tune_cents, -90.0, "tune plus transpose");
        let c = &inst.regions[2];
        assert_eq!((c.vel_low, c.vel_high), (64, 127), "a new group drops the previous group's opcodes");
        assert_eq!(c.loop_frames, None);
        assert_eq!(inst.envelope.release_ms, Some(500.0));
    }

    #[test]
    fn what_the_sampler_cannot_play_is_left_out_and_counted() {
        let text = "\
<region> sample=a.wav
<region> sample=b.wav trigger=release
<region> sample=c.wav seq_length=2 seq_position=2
<region> sample=*sine
<region> lokey=10
<region> sample=d.wav loop_mode=loop_sustain";
        let inst = parse(text, &no_include).unwrap();
        assert_eq!(inst.regions.len(), 2);
        assert!(inst.regions[1].loop_unknown, "loop points from the recording's markers are not read");
        assert_eq!(inst.skipped.values().sum::<usize>(), 4, "{:?}", inst.skipped);
    }

    #[test]
    fn defines_and_includes_expand() {
        let main = "#define $LO 48\n#include \"common.sfz\"\n<region> sample=x.wav lokey=$LO hikey=$HI";
        let include = |name: &str| if name == "common.sfz" { Ok("#define $HI 72\n".to_string()) } else { Err("missing".into()) };
        let inst = parse(main, &include).unwrap();
        assert_eq!((inst.regions[0].key_low, inst.regions[0].key_high), (48, 72));
        let looped = |_: &str| Ok("#include \"self.sfz\"".to_string());
        assert!(parse("#include \"self.sfz\"", &looped).is_err(), "a file that includes itself is refused");
    }

    #[test]
    fn hostile_text_never_panics() {
        for text in [
            "<",
            "<region",
            "<region> sample=",
            "=",
            "<region> sample=a.wav lokey=c99 hikey=-5 lovel=999 hivel=-3 end=-1",
            "/* unterminated",
            "// only a comment",
            "<region> sample=a.wav key=zz offset=1e300 loop_mode=loop_continuous loop_start=9 loop_end=3",
            "<region>sample=é.wav<region>sample=b.wav",
            "#define\n#include",
        ] {
            let _ = parse(text, &no_include);
        }
    }
}
