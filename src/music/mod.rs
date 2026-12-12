//! Music theory: scales, chords and runs.  Pure functions only.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Musical scale / mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Scale {
    // Natural minor (Aeolian), the default: acid, techno, jungle all live here.
    #[default]
    #[serde(alias = "minor")] // as the styles name it
    NaturalMinor,
    Major,
    Dorian,          // minor with raised 6th: BoC, jazz-funk bass lines
    Phrygian,        // minor with b2: flamenco, dark techno
    Lydian,          // major with raised 4th: dreamy, cinematic
    Mixolydian,      // major with b7: blues, funk, classic rock
    Locrian,         // diminished feel: rare, very dark
    HarmonicMinor,   // minor with raised 7th
    MelodicMinor,    // minor with raised 6th and 7th, as it rises
    MajorPentatonic, // major without 4th and 7th
    MinorPentatonic, // universal, hard to go wrong
    Blues,           // minor pentatonic + tritone blue note
    Chromatic,       // all 12 notes: no snapping
}

impl Scale {
    /// Semitone offsets from the root for each degree of this scale.
    pub fn intervals(self) -> &'static [u8] {
        match self {
            Scale::Major => &[0, 2, 4, 5, 7, 9, 11],
            Scale::NaturalMinor => &[0, 2, 3, 5, 7, 8, 10],
            Scale::Dorian => &[0, 2, 3, 5, 7, 9, 10],
            Scale::Phrygian => &[0, 1, 3, 5, 7, 8, 10],
            Scale::Lydian => &[0, 2, 4, 6, 7, 9, 11],
            Scale::Mixolydian => &[0, 2, 4, 5, 7, 9, 10],
            Scale::Locrian => &[0, 1, 3, 5, 6, 8, 10],
            Scale::HarmonicMinor => &[0, 2, 3, 5, 7, 8, 11],
            Scale::MelodicMinor => &[0, 2, 3, 5, 7, 9, 11],
            Scale::MajorPentatonic => &[0, 2, 4, 7, 9],
            Scale::MinorPentatonic => &[0, 3, 5, 7, 10],
            Scale::Blues => &[0, 3, 5, 6, 7, 10],
            Scale::Chromatic => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Scale::Major => "major",
            Scale::NaturalMinor => "natural minor",
            Scale::Dorian => "dorian",
            Scale::Phrygian => "phrygian",
            Scale::Lydian => "lydian",
            Scale::Mixolydian => "mixolydian",
            Scale::Locrian => "locrian",
            Scale::HarmonicMinor => "harmonic minor",
            Scale::MelodicMinor => "melodic minor",
            Scale::MajorPentatonic => "major pentatonic",
            Scale::MinorPentatonic => "minor pentatonic",
            Scale::Blues => "blues",
            Scale::Chromatic => "chromatic",
        }
    }

    pub fn all() -> &'static [Scale] {
        &[
            Scale::NaturalMinor,
            Scale::Major,
            Scale::Dorian,
            Scale::Phrygian,
            Scale::Lydian,
            Scale::Mixolydian,
            Scale::Locrian,
            Scale::HarmonicMinor,
            Scale::MelodicMinor,
            Scale::MajorPentatonic,
            Scale::MinorPentatonic,
            Scale::Blues,
            Scale::Chromatic,
        ]
    }

    /// A scale by its name, in any case, with spaces or underscores.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().replace('_', " ").as_str() {
            "major" | "ionian" => Some(Scale::Major),
            "minor" | "natural minor" | "naturalminor" | "aeolian" => Some(Scale::NaturalMinor),
            "dorian" => Some(Scale::Dorian),
            "phrygian" => Some(Scale::Phrygian),
            "lydian" => Some(Scale::Lydian),
            "mixolydian" | "mixolyd" => Some(Scale::Mixolydian),
            "locrian" => Some(Scale::Locrian),
            "harmonic minor" => Some(Scale::HarmonicMinor),
            "melodic minor" => Some(Scale::MelodicMinor),
            "major pentatonic" => Some(Scale::MajorPentatonic),
            "minor pentatonic" | "pentatonic" | "penta" | "pentatonicminor" => {
                Some(Scale::MinorPentatonic)
            }
            "blues" => Some(Scale::Blues),
            "chromatic" | "chrom" => Some(Scale::Chromatic),
            _ => None,
        }
    }
}

/// Short name for a root note (0=C … 11=B).
pub const ROOT_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

/// Whether `note` (MIDI 0–127) belongs to the scale built on `root` (0–11).
pub fn note_in_scale(note: u8, root: u8, scale: Scale) -> bool {
    let offset = (note % 12 + 12 - root % 12) % 12;
    scale.intervals().contains(&offset)
}

/// Scale degree index (0 = tonic) if `note` is in the scale, else `None`.
pub fn scale_degree(note: u8, root: u8, scale: Scale) -> Option<usize> {
    let offset = (note % 12 + 12 - root % 12) % 12;
    scale.intervals().iter().position(|&i| i == offset)
}

/// All MIDI note numbers (0–127) belonging to the scale.
pub fn scale_notes(root: u8, scale: Scale) -> Vec<u8> {
    (0u8..=127)
        .filter(|&n| note_in_scale(n, root, scale))
        .collect()
}

/// Snap `note` to the nearest note in the given scale (smallest semitone distance).
/// Preserves the note's general register; a note halfway between two goes down.
pub fn snap_to_scale(note: u8, root: u8, scale: Scale) -> u8 {
    if scale == Scale::Chromatic {
        return note;
    }
    let candidates = scale_notes(root, scale);
    candidates
        .into_iter()
        .min_by_key(|&n| (n as i16 - note as i16).unsigned_abs())
        .unwrap_or(note)
}

// ─── Chords ──────────────────────────────────────────────────────────────────

/// Chord quality: the intervals of its notes above the root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChordQuality {
    Major, // 0, 4, 7
    Minor, // 0, 3, 7
    Dim,   // 0, 3, 6
    Aug,   // 0, 4, 8
    Sus2,  // 0, 2, 7
    Sus4,  // 0, 5, 7
    Dom7,  // 0, 4, 7, 10
    Maj7,  // 0, 4, 7, 11
    Min7,  // 0, 3, 7, 10
    Dim7,  // 0, 3, 6, 9
}

impl ChordQuality {
    pub fn intervals(self) -> &'static [i8] {
        match self {
            Self::Major => &[0, 4, 7],
            Self::Minor => &[0, 3, 7],
            Self::Dim => &[0, 3, 6],
            Self::Aug => &[0, 4, 8],
            Self::Sus2 => &[0, 2, 7],
            Self::Sus4 => &[0, 5, 7],
            Self::Dom7 => &[0, 4, 7, 10],
            Self::Maj7 => &[0, 4, 7, 11],
            Self::Min7 => &[0, 3, 7, 10],
            Self::Dim7 => &[0, 3, 6, 9],
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().trim_matches('"') {
            "major" | "maj" | "M" => Some(Self::Major),
            "minor" | "min" | "m" => Some(Self::Minor),
            "dim" | "diminished" => Some(Self::Dim),
            "aug" | "augmented" => Some(Self::Aug),
            "sus2" => Some(Self::Sus2),
            "sus4" | "sus" => Some(Self::Sus4),
            "dom7" | "7" => Some(Self::Dom7),
            "maj7" => Some(Self::Maj7),
            "min7" | "m7" => Some(Self::Min7),
            "dim7" => Some(Self::Dim7),
            _ => None,
        }
    }
}

/// Parse a root note name ("C", "C#", "Db", "A", …) to a MIDI note number
/// in octave 3 (C3 = 48).  Returns `None` on unknown names.
pub fn parse_root(s: &str) -> Option<u8> {
    let pc: u8 = match s.to_uppercase().trim_matches('"') {
        "C" => 0,
        "C#" | "DB" => 1,
        "D" => 2,
        "D#" | "EB" => 3,
        "E" => 4,
        "F" => 5,
        "F#" | "GB" => 6,
        "G" => 7,
        "G#" | "AB" => 8,
        "A" => 9,
        "A#" | "BB" => 10,
        "B" => 11,
        _ => return None,
    };
    Some(48 + pc) // octave 3
}

/// Build a chord as a Vec of MIDI note numbers.
/// `root` is a MIDI note (e.g. 52 = E3), `quality` determines intervals.
pub fn chord(root: u8, quality: ChordQuality) -> Vec<u8> {
    quality
        .intervals()
        .iter()
        .map(|&i| root.saturating_add_signed(i))
        .collect()
}

/// Return the chord notes as u8 semitone pitch-class values (0–11), suitable
/// for loading into a bass pattern via step notes.
pub fn chord_pcs(root: u8, quality: ChordQuality) -> Vec<u8> {
    chord(root, quality).iter().map(|&n| n % 12).collect()
}

// ─── Diatonic chord within a key ─────────────────────────────────────────────

/// Pick a random diatonic triad from `scale` on `root`, seeded by `seed`.
/// Returns (chord_root_midi, ChordQuality).
pub fn random_diatonic_chord(root: u8, scale: Scale, seed: u64) -> (u8, ChordQuality) {
    let intervals = scale.intervals();
    if intervals.is_empty() {
        return (root, ChordQuality::Major);
    }
    let degree = lcg_usize(seed, intervals.len());
    let chord_root = root.saturating_add(intervals[degree]);

    // Determine quality from scale degree (major scale rules approximated for all modes)
    // Triad quality is determined by stacking thirds within the scale.
    let third = intervals[(degree + 2) % intervals.len()];
    let fifth = intervals[(degree + 4) % intervals.len()];
    let third_interval = (third + 12 - intervals[degree]) % 12;
    let fifth_interval = (fifth + 12 - intervals[degree]) % 12;

    let quality = match (third_interval, fifth_interval) {
        (4, 7) => ChordQuality::Major,
        (3, 7) => ChordQuality::Minor,
        (3, 6) => ChordQuality::Dim,
        (4, 8) => ChordQuality::Aug,
        _ => ChordQuality::Minor,
    };
    (chord_root, quality)
}

// ─── Scale runs ──────────────────────────────────────────────────────────────

/// Direction of a scale run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunDirection {
    Up,
    Down,
    UpDown, // ascend then descend (without repeating the peak)
    Random,
}

impl RunDirection {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.to_lowercase().trim_matches('"') {
            "down" | "descend" | "descending" => Self::Down,
            "updown" | "up_down" | "bounce" => Self::UpDown,
            "random" | "rand" => Self::Random,
            _ => Self::Up,
        }
    }
}

/// The notes of a run through `scale` from `root_midi` (one octave), in the
/// given `direction`.
pub fn scale_run(root_midi: u8, scale: Scale, direction: RunDirection, seed: u64) -> Vec<u8> {
    let notes: Vec<u8> = scale
        .intervals()
        .iter()
        .map(|&i| root_midi.saturating_add(i))
        .collect();
    let octave = root_midi.saturating_add(12);
    match direction {
        RunDirection::Up => notes.into_iter().chain([octave]).collect(),
        RunDirection::Down => [octave]
            .into_iter()
            .chain(notes.into_iter().rev())
            .collect(),
        RunDirection::UpDown => {
            let down: Vec<u8> = notes.iter().rev().skip(1).copied().collect();
            notes.into_iter().chain(down).collect()
        }
        RunDirection::Random => {
            let mut shuffled = notes;
            for i in (1..shuffled.len()).rev() {
                let j = lcg_usize(seed.wrapping_add(i as u64), i + 1);
                shuffled.swap(i, j);
            }
            shuffled
        }
    }
}

// ─── Seeded randomness (deterministic, allocation-free) ──────────────────────

/// Single step of a 64-bit LCG.
fn lcg_step(state: u64) -> u64 {
    state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407)
}

/// LCG-derived usize in [0, n).
fn lcg_usize(seed: u64, n: usize) -> usize {
    let s = lcg_step(seed);
    ((s >> 33) as usize) % n
}
