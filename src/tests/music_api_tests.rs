// ─── tests/music_api_tests.rs ────────────────────────────────────────────────
// Chords, root names, diatonic chords and run directions.

use crate::music::{
    ChordQuality, RunDirection, Scale, chord, chord_pcs, parse_root, random_diatonic_chord,
};

#[test]
fn parse_root_naturals() {
    let naturals = [
        ("C", 0u8),
        ("D", 2),
        ("E", 4),
        ("F", 5),
        ("G", 7),
        ("A", 9),
        ("B", 11),
    ];
    for (name, pc) in &naturals {
        let midi = parse_root(name).expect(name);
        assert_eq!(midi % 12, *pc, "{name}");
        assert_eq!(midi / 12, 4, "{name} should be in octave 4 (midi 48-59)"); // 48 = C3
    }
}

#[test]
fn parse_root_sharps() {
    let sharps = [("C#", 1u8), ("D#", 3), ("F#", 6), ("G#", 8), ("A#", 10)];
    for (name, pc) in &sharps {
        let midi = parse_root(name).expect(name);
        assert_eq!(midi % 12, *pc, "{name}");
    }
}

#[test]
fn parse_root_flats() {
    let flats = [("Db", 1u8), ("Eb", 3), ("Gb", 6), ("Ab", 8), ("Bb", 10)];
    for (name, pc) in &flats {
        let midi = parse_root(name).expect(name);
        assert_eq!(midi % 12, *pc, "{name}");
    }
}

#[test]
fn parse_root_unknown_returns_none() {
    assert!(parse_root("X").is_none());
    assert!(parse_root("").is_none());
    assert!(parse_root("H").is_none());
    assert!(parse_root("Cb").is_none()); // not in our map
}

#[test]
fn parse_root_all_twelve_pitch_classes_covered() {
    let names = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    for (i, name) in names.iter().enumerate() {
        let midi = parse_root(name).unwrap();
        assert_eq!(midi % 12, i as u8, "{name}");
    }
}

#[test]
fn chord_quality_all_canonical_names() {
    let cases = [
        ("major", ChordQuality::Major),
        ("minor", ChordQuality::Minor),
        ("dim", ChordQuality::Dim),
        ("aug", ChordQuality::Aug),
        ("sus2", ChordQuality::Sus2),
        ("sus4", ChordQuality::Sus4),
        ("dom7", ChordQuality::Dom7),
        ("maj7", ChordQuality::Maj7),
        ("min7", ChordQuality::Min7),
        ("dim7", ChordQuality::Dim7),
    ];
    for (s, expected) in &cases {
        assert_eq!(ChordQuality::from_str(s), Some(*expected), "{s}");
    }
}

#[test]
fn chord_quality_aliases() {
    assert_eq!(ChordQuality::from_str("maj"), Some(ChordQuality::Major));
    assert_eq!(ChordQuality::from_str("min"), Some(ChordQuality::Minor));
    assert_eq!(ChordQuality::from_str("sus"), Some(ChordQuality::Sus4));
    assert_eq!(ChordQuality::from_str("7"), Some(ChordQuality::Dom7));
    assert_eq!(ChordQuality::from_str("m7"), Some(ChordQuality::Min7));
    assert_eq!(
        ChordQuality::from_str("diminished"),
        Some(ChordQuality::Dim)
    );
    assert_eq!(ChordQuality::from_str("augmented"), Some(ChordQuality::Aug));
}

#[test]
fn chord_quality_case_insensitive() {
    assert_eq!(ChordQuality::from_str("MAJOR"), Some(ChordQuality::Major));
    assert_eq!(ChordQuality::from_str("Minor"), Some(ChordQuality::Minor));
    assert_eq!(ChordQuality::from_str("DIM7"), Some(ChordQuality::Dim7));
}

#[test]
fn chord_quality_unknown_returns_none() {
    assert!(ChordQuality::from_str("xyz").is_none());
    assert!(ChordQuality::from_str("").is_none());
}

#[test]
fn chord_major_intervals() {
    let root = parse_root("C").unwrap(); // C3 = 48
    let notes = chord(root, ChordQuality::Major);
    assert_eq!(notes, vec![48, 52, 55]); // C, E, G
}

#[test]
fn chord_minor_intervals() {
    let root = parse_root("A").unwrap(); // A3 = 57
    let notes = chord(root, ChordQuality::Minor);
    assert_eq!(notes, vec![57, 60, 64]); // A, C, E
}

#[test]
fn chord_dim_intervals() {
    let root = parse_root("B").unwrap(); // B3 = 59
    let notes = chord(root, ChordQuality::Dim);
    assert_eq!(notes, vec![59, 62, 65]); // B, D, F
}

#[test]
fn chord_aug_intervals() {
    let root = parse_root("C").unwrap();
    let notes = chord(root, ChordQuality::Aug);
    assert_eq!(notes[1] - notes[0], 4);
    assert_eq!(notes[2] - notes[0], 8);
}

#[test]
fn chord_sus2_intervals() {
    let root = parse_root("C").unwrap();
    let notes = chord(root, ChordQuality::Sus2);
    assert_eq!(notes[1] - notes[0], 2);
    assert_eq!(notes[2] - notes[0], 7);
}

#[test]
fn chord_sus4_intervals() {
    let root = parse_root("C").unwrap();
    let notes = chord(root, ChordQuality::Sus4);
    assert_eq!(notes[1] - notes[0], 5);
    assert_eq!(notes[2] - notes[0], 7);
}

#[test]
fn chord_dom7_has_four_notes() {
    let root = parse_root("G").unwrap();
    let notes = chord(root, ChordQuality::Dom7);
    assert_eq!(notes.len(), 4);
    assert_eq!(notes[1] - notes[0], 4); // major third
    assert_eq!(notes[2] - notes[0], 7); // perfect fifth
    assert_eq!(notes[3] - notes[0], 10); // minor seventh
}

#[test]
fn chord_maj7_has_four_notes() {
    let root = parse_root("C").unwrap();
    let notes = chord(root, ChordQuality::Maj7);
    assert_eq!(notes.len(), 4);
    assert_eq!(notes[3] - notes[0], 11); // major seventh
}

#[test]
fn chord_min7_has_four_notes() {
    let root = parse_root("A").unwrap();
    let notes = chord(root, ChordQuality::Min7);
    assert_eq!(notes.len(), 4);
    assert_eq!(notes[1] - notes[0], 3); // minor third
    assert_eq!(notes[3] - notes[0], 10); // minor seventh
}

#[test]
fn chord_all_notes_in_valid_midi_range() {
    for q in [
        ChordQuality::Major,
        ChordQuality::Minor,
        ChordQuality::Dim,
        ChordQuality::Aug,
        ChordQuality::Sus2,
        ChordQuality::Sus4,
        ChordQuality::Dom7,
        ChordQuality::Maj7,
        ChordQuality::Min7,
        ChordQuality::Dim7,
    ] {
        let notes = chord(48, q);
        for &n in &notes {
            assert!(n <= 127, "{q:?} produced out-of-range MIDI note {n}");
        }
    }
}

#[test]
fn chord_pcs_c_major() {
    let root = parse_root("C").unwrap();
    let pcs = chord_pcs(root, ChordQuality::Major);
    // C=0, E=4, G=7
    assert_eq!(pcs, vec![0, 4, 7]);
}

#[test]
fn chord_pcs_all_in_range_0_to_11() {
    let root = parse_root("B").unwrap(); // B3 = 59, highest octave-3 root
    let pcs = chord_pcs(root, ChordQuality::Dom7);
    for &pc in &pcs {
        assert!(pc < 12, "pitch class {pc} out of range");
    }
}

#[test]
fn random_diatonic_chord_root_in_natural_minor() {
    let root = parse_root("A").unwrap();
    let (chord_root, _) = random_diatonic_chord(root, Scale::NaturalMinor, 42);
    // A natural minor offsets: 0,2,3,5,7,8,10
    let offset = (chord_root % 12 + 12 - root % 12) % 12;
    let minor_offsets = [0u8, 2, 3, 5, 7, 8, 10];
    assert!(
        minor_offsets.contains(&offset),
        "chord root offset {offset} not in A natural minor"
    );
}

#[test]
fn random_diatonic_chord_is_deterministic() {
    let root = parse_root("C").unwrap();
    let (r1, q1) = random_diatonic_chord(root, Scale::Major, 999);
    let (r2, q2) = random_diatonic_chord(root, Scale::Major, 999);
    assert_eq!(r1, r2);
    assert_eq!(q1, q2);
}

#[test]
fn random_diatonic_chord_different_seeds_may_differ() {
    let root = parse_root("C").unwrap();
    // With many seeds, results should not all be identical
    let results: Vec<_> = (0..20)
        .map(|s| random_diatonic_chord(root, Scale::Major, s).0)
        .collect();
    let all_same = results.iter().all(|&r| r == results[0]);
    assert!(!all_same, "all 20 seeds produced the same chord root");
}

#[test]
fn run_direction_all_variants() {
    assert_eq!(RunDirection::from_str("up"), RunDirection::Up);
    assert_eq!(RunDirection::from_str("down"), RunDirection::Down);
    assert_eq!(RunDirection::from_str("updown"), RunDirection::UpDown);
    assert_eq!(RunDirection::from_str("random"), RunDirection::Random);
    assert_eq!(RunDirection::from_str("ascending"), RunDirection::Up); // default
}

#[test]
fn run_direction_aliases() {
    assert_eq!(RunDirection::from_str("descend"), RunDirection::Down);
    assert_eq!(RunDirection::from_str("descending"), RunDirection::Down);
    assert_eq!(RunDirection::from_str("up_down"), RunDirection::UpDown);
    assert_eq!(RunDirection::from_str("bounce"), RunDirection::UpDown);
    assert_eq!(RunDirection::from_str("rand"), RunDirection::Random);
}

#[test]
fn run_direction_unknown_defaults_to_up() {
    assert_eq!(RunDirection::from_str(""), RunDirection::Up);
    assert_eq!(RunDirection::from_str("sideways"), RunDirection::Up);
}

#[test]
fn scale_run_up_climbs_the_scale_to_the_octave() {
    let run = crate::music::scale_run(57, Scale::NaturalMinor, RunDirection::Up, 0);
    assert_eq!(run, [57, 59, 60, 62, 64, 65, 67, 69]);
}

#[test]
fn scale_run_down_is_up_reversed() {
    let up = crate::music::scale_run(48, Scale::Dorian, RunDirection::Up, 0);
    let down = crate::music::scale_run(48, Scale::Dorian, RunDirection::Down, 0);
    assert_eq!(down, up.into_iter().rev().collect::<Vec<_>>());
}

#[test]
fn scale_run_up_down_does_not_repeat_the_peak() {
    let run = crate::music::scale_run(60, Scale::MinorPentatonic, RunDirection::UpDown, 0);
    assert_eq!(run, [60, 63, 65, 67, 70, 67, 65, 63, 60]);
}

#[test]
fn scale_run_random_is_a_seeded_permutation() {
    let a = crate::music::scale_run(60, Scale::Major, RunDirection::Random, 7);
    assert_eq!(
        a,
        crate::music::scale_run(60, Scale::Major, RunDirection::Random, 7)
    );
    let mut sorted = a.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, [60, 62, 64, 65, 67, 69, 71]);
}
