//! Two applications on the same virtual display, linked only by their ALSA ports.
use super::app::{App, Opts};
use super::tree::Tree;
use alsa::seq::{PortSubscribeIter, QuerySubsType, Seq};
use kapellmeister::model::PPQ;
use serde_json::{Value, json};

const BEAT: u64 = PPQ as u64;
const BAR: u64 = 4 * BEAT;

fn command(app: &App, body: Value) {
    let (status, reply) = app.post("/api/cmd", body);
    assert_eq!(status, 200, "command refused: {reply}");
}

fn clock_port(app: &App, peer: i64, direction: &str) -> String {
    app.until("the other app's ALSA port", 5.0, |app| {
        let routes = app.get("/api/midi/routes").1;
        let port = routes["ports"]
            .as_array()?
            .iter()
            .find(|p| p["client"] == peer && p[direction] == true)?["port"]
            .as_i64()?;
        Some(format!("{peer}:{port}"))
    })
}

fn set_clock(app: &App, input: Option<&str>, output: Option<&str>) {
    let clock = json!({"input":input,"output":output});
    let (status, reply) = app.put("/api/midi/studio", json!({"clock":clock}));
    assert_eq!(status, 200, "clock settings: {reply}");
    assert_eq!(reply["clock"], clock);
}

// Read the transport's bar.beat.tick as shown on the real window.
fn tick(tree: &Tree) -> Option<u64> {
    let position = tree.by_id("transport.position")?.name()?;
    let (bar, rest) = position.split_once('.')?;
    let (beat, ticks) = rest.split_once('.')?;
    let bar = bar.parse::<u64>().ok()?.checked_sub(1)?;
    let beat = beat.parse::<u64>().ok()?.checked_sub(1)?;
    if ticks.len() != 3 {
        return None;
    }
    let ticks = ticks.parse::<u64>().ok()?;
    (beat < 4 && ticks < BEAT).then(|| bar * BAR + beat * BEAT + ticks)
}

fn playing(app: &App, expected: bool) {
    let state = if expected {
        "transport playing and PLAY lit"
    } else {
        "transport stopped and PLAY off"
    };
    app.until(state, 5.0, |app| {
        (app.get("/api/project").1["performance"]["playing"] == expected
            && app.tree().by_id("transport.play")?.toggled == Some(expected))
        .then_some(())
    });
}

fn midi_tempo(app: &App) {
    app.until("97 BPM from MIDI", 5.0, |app| {
        let tree = app.tree();
        let bpm = tree
            .by_id("transport.tempo.source")?
            .name()?
            .strip_prefix("MIDI ")?
            .strip_suffix(" BPM")?
            .parse::<f64>()
            .ok()?;
        // Allow the follower's 5% phase correction plus pulse timing and display rounding.
        ((bpm - 97.0).abs() <= 6.0).then_some(())
    });
}

#[test]
#[ignore = "requires two real windows, private sound servers and an ALSA sequencer"]
fn ci_14_clock_sync() {
    let options = || Opts {
        ui: "next",
        ..Opts::default()
    };
    let leader = App::start(options());
    let follower = leader.peer(options());
    let client = |a: &App| {
        a.get("/api/midi/routes").1["client"]
            .as_i64()
            .expect("ALSA sequencer")
    };
    let leader_id = client(&leader);
    let from = clock_port(&follower, leader_id, "input");
    let to = clock_port(&leader, client(&follower), "output");
    command(&leader, json!({"cmd":"set_tempo","bpm":97}));

    // First prove that the follower plays its own 190 BPM timeline change.
    command(
        &follower,
        json!({"cmd":"set_loop_region","region":{"start":0,"end":64*BAR}}),
    );
    command(
        &follower,
        json!({"cmd":"set_tempo_change","tick":240,"bpm":190}),
    );
    follower.click(&follower.by_id("transport.play"));
    follower.until("190 BPM from the song", 5.0, |app| {
        (app.tree().by_id("transport.tempo.source")?.name() == Some("Song 190.0 BPM")).then_some(())
    });
    follower.click(&follower.by_id("transport.stop"));
    playing(&follower, false);

    set_clock(&follower, Some(&from), None);
    let sequencer =
        Seq::open(None, Some(alsa::Direction::Playback), false).expect("ALSA sequencer");
    let (source, destination) = (from.parse().unwrap(), to.parse().unwrap());
    follower.until("follower subscribed to leader clock", 5.0, |_| {
        PortSubscribeIter::new(&sequencer, source, QuerySubsType::READ)
            .any(|s| s.get_dest() == destination)
            .then_some(())
    });
    set_clock(&leader, None, Some(&to));
    leader.focus();
    leader.click(&leader.by_id("transport.play"));
    playing(&follower, true);
    midi_tempo(&follower);
    leader.click(&leader.by_id("transport.stop"));
    playing(&follower, false);

    // Reconnect the sender to a stopped follower at a later bar. Starting at zero
    // would let both clocks look in sync even if Song Position/Continue were lost.
    set_clock(&leader, None, None);
    leader.click(&leader.by_id("transport.play"));
    leader.until("leader past the first bar", 8.0, |app| {
        (tick(&app.tree())? >= BAR).then_some(())
    });
    playing(&follower, false);
    set_clock(&leader, None, Some(&to));
    playing(&follower, true);

    let spp = follower.until("the leader's Song Position and Continue", 5.0, |app| {
        let events = app.get("/api/midi/monitor?since=0").1;
        let mut position = None;
        for event in events.as_array()? {
            if event["dir"] != "in" || event["client"] != leader_id {
                continue;
            }
            let msg = &event["msg"];
            match msg["type"].as_str()? {
                "song_position" => position = msg["sixteenths"].as_u64(),
                "continue" if position.is_some_and(|p| p >= 16) => return position,
                _ => {}
            }
        }
        None
    });
    midi_tempo(&follower);
    for advance in [BEAT, BEAT + BAR] {
        let target = spp * (BEAT / 4) + advance;
        let first = leader.until("next position on leader", 7.0, |app| {
            tick(&app.tree()).filter(|t| *t >= target)
        });
        let heard = tick(&follower.tree()).expect("follower position");
        let last = tick(&leader.tree()).expect("leader position");
        // Poll two independent windows. One sixteenth covers their frame times
        // and the MIDI phase correction while distinguishing different beats.
        let margin = BEAT / 4;
        assert!(
            heard + margin >= first && heard <= last + margin,
            "leader {first}..{last} ticks, follower {heard}; Song Position {spp}"
        );
    }
    follower.shot("following-midi-clock");
    leader.click(&leader.by_id("transport.stop"));
    playing(&follower, false);
}
