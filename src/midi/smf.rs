//! Standard MIDI File building blocks: writing variable-length quantities
//! and track chunks, and reading notes and tempo out of a parsed file.

use midly::{MetaMessage, MidiMessage, Smf, TrackEvent, TrackEventKind};

/// Pulses per quarter note in files this program writes.
pub const PPQ: u16 = 480;

/// Encode an unsigned integer as an SMF variable-length quantity.
/// 7 bits per byte, MSB (0x80) set on every byte except the last.
pub fn write_vlq(mut v: u32, out: &mut Vec<u8>) {
    // Collect 7-bit groups least-significant first, then emit
    // most-significant first with the continuation bit on every byte
    // except the last.
    let mut groups = [0u8; 5];
    let mut len = 0;
    loop {
        groups[len] = (v & 0x7F) as u8;
        len += 1;
        v >>= 7;
        if v == 0 {
            break;
        }
    }
    for i in (0..len).rev() {
        if i > 0 {
            out.push(groups[i] | 0x80);
        } else {
            out.push(groups[i]);
        }
    }
}

/// Write an MTrk chunk containing `body`, preceded by the "MTrk" tag and
/// a big-endian u32 length.
pub fn append_track(file: &mut Vec<u8>, body: &[u8]) {
    file.extend_from_slice(b"MTrk");
    file.extend_from_slice(&(body.len() as u32).to_be_bytes());
    file.extend_from_slice(body);
}

/// Append a "track name" meta event (0xFF 0x03) at delta 0.
pub fn write_track_name(body: &mut Vec<u8>, name: &str) {
    body.push(0); // delta
    body.push(0xFF);
    body.push(0x03);
    write_vlq(name.len() as u32, body);
    body.extend_from_slice(name.as_bytes());
}

/// Melodic note event (SMF NoteOn → matched NoteOff), resolved to
/// absolute ticks.  `end_tick - start_tick` is the note's sustain in
/// SMF ticks.
#[derive(Clone, Copy, Debug)]
pub struct NoteEvent {
    pub start_tick: u32,
    pub end_tick: u32,
    pub pitch: u8,
    pub velocity: u8,
}

/// First SetTempo meta in any track, converted to BPM.  None if no
/// tempo meta exists (the importer then falls back to 120 BPM).
pub fn extract_bpm(smf: &Smf<'_>) -> Option<f32> {
    for track in &smf.tracks {
        for ev in track {
            if let TrackEventKind::Meta(MetaMessage::Tempo(us_per_quarter)) = ev.kind {
                let us = us_per_quarter.as_int() as f64;
                if us > 0.0 {
                    return Some((60_000_000.0 / us) as f32);
                }
            }
        }
    }
    None
}

/// Walk one track's event stream, pairing NoteOn↔NoteOff into
/// `NoteEvent`s with absolute tick timings.  Un-matched NoteOns at end
/// of track are dropped (DAW bugs, common enough in real-world SMFs).
pub fn extract_notes(track: &[TrackEvent<'_>]) -> Vec<NoteEvent> {
    let mut out = Vec::new();
    // pending[channel][pitch] → (start_tick, velocity).  Channel-aware so
    // a single track with multiple channels still pairs correctly.
    let mut pending: [[Option<(u32, u8)>; 128]; 16] =
        std::array::from_fn(|_| std::array::from_fn(|_| None));
    let mut tick = 0u32;
    for ev in track {
        tick = tick.saturating_add(ev.delta.as_int());
        if let TrackEventKind::Midi { channel, message } = ev.kind {
            let ch = channel.as_int() as usize;
            match message {
                MidiMessage::NoteOn { key, vel } => {
                    let k = key.as_int() as usize;
                    let v = vel.as_int();
                    if v > 0 {
                        pending[ch][k] = Some((tick, v));
                    } else {
                        // NoteOn vel=0 is a running-status NoteOff.
                        if let Some((start, vel)) = pending[ch][k].take() {
                            out.push(NoteEvent {
                                start_tick: start,
                                end_tick: tick.max(start + 1),
                                pitch: k as u8,
                                velocity: vel,
                            });
                        }
                    }
                }
                MidiMessage::NoteOff { key, .. } => {
                    let k = key.as_int() as usize;
                    if let Some((start, vel)) = pending[ch][k].take() {
                        out.push(NoteEvent {
                            start_tick: start,
                            end_tick: tick.max(start + 1),
                            pitch: k as u8,
                            velocity: vel,
                        });
                    }
                }
                _ => {}
            }
        }
    }
    out
}
