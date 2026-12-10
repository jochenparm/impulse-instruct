// ─── tests/midi_import_tests.rs ──────────────────────────────────────────────
// Reading tempo and notes out of a Standard MIDI File built in memory.

use crate::midi::smf::{extract_bpm, extract_notes, write_vlq};
use midly::Smf;

/// Build a minimal Type-1 SMF with the given PPQ and one track per
/// `TrackBlueprint`.  Track 0 is the tempo/meta track.
struct TrackBlueprint {
    name: &'static str,
    notes: Vec<(u32, u32, u8, u8, u8)>, // (on_tick, off_tick, pitch, velocity, channel)
}

/// Append a variable-length quantity (VLQ) — reuses the exporter's writer
/// so we know every test fixture uses canonical deltas.
fn push_vlq(buf: &mut Vec<u8>, v: u32) {
    write_vlq(v, buf);
}

fn build_smf(ppq: u16, tempo_bpm: Option<f32>, tracks: &[TrackBlueprint]) -> Vec<u8> {
    let mut file = Vec::new();
    // MThd
    file.extend_from_slice(b"MThd");
    file.extend_from_slice(&6u32.to_be_bytes());
    file.extend_from_slice(&1u16.to_be_bytes()); // format 1
    let ntrks = 1 + tracks.len() as u16; // +1 for the tempo track
    file.extend_from_slice(&ntrks.to_be_bytes());
    file.extend_from_slice(&ppq.to_be_bytes());

    // Tempo track
    let mut tempo_body = Vec::new();
    if let Some(bpm) = tempo_bpm {
        let us_per_q = (60_000_000.0 / bpm) as u32;
        tempo_body.push(0); // delta
        tempo_body.push(0xFF);
        tempo_body.push(0x51);
        tempo_body.push(0x03);
        tempo_body.push(((us_per_q >> 16) & 0xFF) as u8);
        tempo_body.push(((us_per_q >> 8) & 0xFF) as u8);
        tempo_body.push((us_per_q & 0xFF) as u8);
    }
    tempo_body.push(0);
    tempo_body.push(0xFF);
    tempo_body.push(0x2F);
    tempo_body.push(0x00); // EoT

    append_mtrk(&mut file, &tempo_body);

    // Each note track
    for t in tracks {
        let mut body = Vec::new();
        // Track name
        body.push(0);
        body.push(0xFF);
        body.push(0x03);
        push_vlq(&mut body, t.name.len() as u32);
        body.extend_from_slice(t.name.as_bytes());

        // Flatten (on, off) events, sort by tick.
        let mut events: Vec<(u32, Vec<u8>)> = Vec::new();
        for &(on, off, pitch, vel, chan) in &t.notes {
            let chan = chan & 0x0F;
            events.push((on, vec![0x90 | chan, pitch, vel]));
            events.push((off, vec![0x80 | chan, pitch, 0]));
        }
        events.sort_by_key(|(tick, _)| *tick);
        let mut prev = 0u32;
        for (tick, bytes) in &events {
            push_vlq(&mut body, tick - prev);
            body.extend_from_slice(bytes);
            prev = *tick;
        }
        body.push(0);
        body.push(0xFF);
        body.push(0x2F);
        body.push(0x00);
        append_mtrk(&mut file, &body);
    }
    file
}

fn append_mtrk(file: &mut Vec<u8>, body: &[u8]) {
    file.extend_from_slice(b"MTrk");
    file.extend_from_slice(&(body.len() as u32).to_be_bytes());
    file.extend_from_slice(body);
}

#[test]
fn extract_bpm_reads_first_tempo_meta() {
    let smf = build_smf(
        480,
        Some(140.0),
        &[TrackBlueprint {
            name: "rh",
            notes: vec![(0, 120, 60, 100, 0)],
        }],
    );
    let parsed = Smf::parse(&smf).unwrap();
    let bpm = extract_bpm(&parsed).unwrap();
    // 60_000_000 / (60_000_000 / 140) rounded back to bpm — tiny rounding drift.
    assert!((bpm - 140.0).abs() < 0.5, "got {bpm}");
}

#[test]
fn extract_bpm_returns_none_when_no_tempo_meta() {
    // build_smf omits tempo when `None`, so no SetTempo bytes are emitted.
    let smf = build_smf(
        480,
        None,
        &[TrackBlueprint {
            name: "rh",
            notes: vec![(0, 120, 60, 100, 0)],
        }],
    );
    let parsed = Smf::parse(&smf).unwrap();
    assert!(extract_bpm(&parsed).is_none());
}

#[test]
fn extract_notes_pairs_noteon_and_noteoff() {
    let smf = build_smf(
        480,
        Some(120.0),
        &[TrackBlueprint {
            name: "rh",
            notes: vec![(0, 240, 60, 90, 0), (240, 480, 64, 120, 0)],
        }],
    );
    let parsed = Smf::parse(&smf).unwrap();
    let notes = extract_notes(&parsed.tracks[1]);
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[0].pitch, 60);
    assert_eq!(notes[0].start_tick, 0);
    assert_eq!(notes[0].end_tick, 240);
    assert_eq!(notes[0].velocity, 90);
    assert_eq!(notes[1].pitch, 64);
    assert_eq!(notes[1].start_tick, 240);
    assert_eq!(notes[1].end_tick, 480);
}
