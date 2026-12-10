//! Key and velocity zones for the Sampler: a multi-sampled instrument in one sample.
//!
//! The host joins every recording of an instrument (each note, each velocity layer) into one
//! sample, one after another, and describes where each recording sits and which keys and
//! velocities play it. The Sampler then picks the zone (or the layered zones) that cover each
//! note. The description is stored as plain text, so it fits the opaque state of an instrument
//! insert and survives sessions, bundles and undo unchanged:
//!
//! ```text
//! wavecraft-zones 1
//! # start end root lo hi vlo vhi gain_db tune_cents loop_start loop_end flags
//! 0 96000 60 0 63 1 127 0 0 - - -
//! 96008 192008 72 64 127 1 127 -3 5 120000 180000 o
//! ```
//!
//! Frames count from the start of the joined sample. `-` means "none" for a loop point and "no
//! flags" for the last column; flag `o` plays the zone to its end whatever the note length.

/// One recording in the joined sample and the notes that play it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zone {
    /// First frame of the recording in the joined sample.
    pub start: u64,
    /// Frame after its last one.
    pub end: u64,
    /// The key the recording sounds at unchanged (fractional for detuned recordings).
    pub root: f32,
    pub key_low: u8,
    pub key_high: u8,
    pub vel_low: u8,
    pub vel_high: u8,
    pub gain_db: f32,
    pub tune_cents: f32,
    /// Frames (in the joined sample) to loop between while the note is held.
    pub loop_frames: Option<(u64, u64)>,
    /// Plays to its end after the note is released (drums, one-shot effects).
    pub one_shot: bool,
}

impl Zone {
    /// Whether a note with this key and velocity plays the zone.
    pub fn covers(&self, key: u8, vel: u8) -> bool {
        (self.key_low..=self.key_high).contains(&key) && (self.vel_low..=self.vel_high).contains(&vel)
    }
}

/// Every zone of a multi-sampled instrument, in the order they were written.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Zones {
    pub zones: Vec<Zone>,
}

const MAGIC: &str = "wavecraft-zones 1";
/// More zones than any real instrument needs (the largest free pianos have a few thousand).
pub const MAX_ZONES: usize = 16_384;

impl Zones {
    /// The text form stored on the instrument insert.
    pub fn to_text(&self) -> String {
        let mut out = String::from(MAGIC);
        out.push_str("\n# start end root lo hi vlo vhi gain_db tune_cents loop_start loop_end flags\n");
        for z in &self.zones {
            let (ls, le) = z.loop_frames.map_or(("-".to_string(), "-".to_string()), |(a, b)| (a.to_string(), b.to_string()));
            out.push_str(&format!(
                "{} {} {} {} {} {} {} {} {} {} {} {}\n",
                z.start,
                z.end,
                z.root,
                z.key_low,
                z.key_high,
                z.vel_low,
                z.vel_high,
                z.gain_db,
                z.tune_cents,
                ls,
                le,
                if z.one_shot { "o" } else { "-" }
            ));
        }
        out
    }

    /// Reads [`Zones::to_text`]. The data is hostile input: anything malformed is refused as a
    /// whole (`None`), so a damaged map never plays half an instrument. Zones whose recording is
    /// empty, and key or velocity ranges given high-to-low, are corrected rather than refused.
    pub fn parse(data: &[u8]) -> Option<Zones> {
        let text = std::str::from_utf8(data).ok()?;
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
        if lines.next()? != MAGIC {
            return None;
        }
        let mut zones = Vec::new();
        for line in lines {
            if zones.len() >= MAX_ZONES {
                return None;
            }
            let f: Vec<&str> = line.split_whitespace().collect();
            let [start, end, root, lo, hi, vlo, vhi, gain, tune, ls, le, flags] = f.as_slice() else {
                return None;
            };
            let num = |s: &str| s.parse::<f32>().ok().filter(|x| x.is_finite());
            let frame = |s: &str| s.parse::<u64>().ok();
            let key = |s: &str| s.parse::<u8>().ok().filter(|k| *k <= 127);
            let (start, end) = (frame(start)?, frame(end)?);
            let loop_frames = match (*ls, *le) {
                ("-", "-") => None,
                (a, b) => {
                    let (a, b) = (frame(a)?, frame(b)?);
                    (a < b && a >= start && b <= end).then_some((a, b))
                }
            };
            let (lo, hi, vlo, vhi) = (key(lo)?, key(hi)?, key(vlo)?.max(1), key(vhi)?.max(1));
            zones.push(Zone {
                start,
                end: end.max(start),
                root: num(root)?.clamp(-128.0, 255.0),
                key_low: lo.min(hi),
                key_high: lo.max(hi),
                vel_low: vlo.min(vhi),
                vel_high: vlo.max(vhi),
                gain_db: num(gain)?.clamp(-144.0, 24.0),
                tune_cents: num(tune)?.clamp(-9600.0, 9600.0),
                loop_frames,
                one_shot: match *flags {
                    "-" => false,
                    "o" => true,
                    _ => return None,
                },
            });
        }
        Some(Zones { zones })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(start: u64, end: u64) -> Zone {
        Zone {
            start,
            end,
            root: 60.0,
            key_low: 0,
            key_high: 127,
            vel_low: 1,
            vel_high: 127,
            gain_db: 0.0,
            tune_cents: 0.0,
            loop_frames: None,
            one_shot: false,
        }
    }

    #[test]
    fn text_round_trips() {
        let mut b = zone(100, 900);
        b.root = 61.5;
        b.loop_frames = Some((200, 800));
        b.one_shot = true;
        b.gain_db = -3.25;
        let z = Zones { zones: vec![zone(0, 90), b] };
        assert_eq!(Zones::parse(z.to_text().as_bytes()), Some(z));
    }

    #[test]
    fn damaged_maps_are_refused_whole() {
        let good = Zones { zones: vec![zone(0, 10)] }.to_text();
        assert!(Zones::parse(good.as_bytes()).is_some());
        for bad in [
            String::new(),
            "something else\n".to_string(),
            good.replace(" - - -", " - -"),
            good.replace("60", "NaN"),
            good.replace(" 0 127 1 127", " 0 300 1 127"),
            good.replace(" - - -", " 5 - -"),
            good.replace(" - - -", " - - x"),
            good.replace("0 10", "-1 10"),
        ] {
            assert_eq!(Zones::parse(bad.as_bytes()), None, "{bad:?}");
        }
        assert_eq!(Zones::parse(&[0xff, 0xfe, 0x00]), None);
    }

    #[test]
    fn a_loop_outside_its_recording_is_dropped() {
        let mut z = zone(100, 200);
        z.loop_frames = Some((50, 150));
        let back = Zones::parse(Zones { zones: vec![z] }.to_text().as_bytes()).unwrap();
        assert_eq!(back.zones[0].loop_frames, None);
    }
}
