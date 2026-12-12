use super::*;

#[test]
fn pasting_shared_clips_keeps_cut_midi_ramps_and_hidden_events() {
    use crate::model::{
        MidiLane, MidiPoint,
        MidiShape::{Linear, Step},
    };

    let cc = MidiLane::Control { controller: 74 };
    let ramp = [MidiPoint::new(0, 63, Linear), MidiPoint::new(960, 64, Step)];
    let set = |lane, points| Command::SetMidiLane {
        clip: CLIP,
        lane,
        points,
        allow_tail: false,
    };
    let src = apply(
        source(),
        vec![
            set(cc, vec![MidiPoint::at(&ramp, 360).unwrap(), ramp[1]]),
            set(MidiLane::PitchBend, vec![MidiPoint::new(360, -450, Step)]),
            set(MidiLane::Program, vec![MidiPoint::new(3200, 23, Step)]),
            Command::SetClipLength {
                clip: CLIP,
                len: 1920,
            },
        ],
    );
    let mut selection = EditSelection::default();
    selection.time(vec![TRACK], 720, 2160);
    let copied = Payload::copy(&src.project, &selection.items).unwrap();
    selection.clear();
    let dest = Session::default();
    let cmds = copied.plan(&dest.project, &selection).unwrap();
    let pasted = apply(dest, cmds).project;
    let track = &pasted.tracks[0];
    assert_eq!(track.clips.len(), 1);
    assert_eq!(track.timeline.len(), 2);
    let clip = &track.clips[0];
    assert_eq!(clip.len, 1920);
    assert_eq!(clip.midi, src.project.clip(CLIP).unwrap().1.midi);
    let points: Vec<_> = clip.midi_lane(cc).collect();
    assert_eq!(MidiPoint::at(&points, 480).unwrap().value, 64);
}
