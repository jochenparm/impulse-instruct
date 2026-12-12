//! Seeded two-hour jam replay through `apply_tx` and Surge XT state capture.

use std::path::Path;

use kapellmeister::command::{At, Author, Command, NoteSpec, Session, Transaction, apply_tx};
use kapellmeister::engine::supervisor::{Seed, SlotKey};
use kapellmeister::model::{ClipId, ParamTarget, Role, SceneId, TrackId};
use kapellmeister::projects::file::Content;
use kapellmeister::projects::folder::{Files, files};
use km_ipc::client::HelperClient;
use km_ipc::handover::{finish_cycle, start_cycle, write_events, write_transport};
use km_ipc::shm::{Chain, EV_PARAM, Event, TAIL, Transport};
use km_ipc::wire::{Format, Reply, Request};
use std::os::fd::AsFd;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    Small,
    Clip,
    State,
    Checkpoint,
}

impl ChangeKind {
    pub const ALL: [ChangeKind; 4] = [
        ChangeKind::Small,
        ChangeKind::Clip,
        ChangeKind::State,
        ChangeKind::Checkpoint,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ChangeKind::Small => "small",
            ChangeKind::Clip => "clip",
            ChangeKind::State => "state",
            ChangeKind::Checkpoint => "checkpoint",
        }
    }
}

pub struct LandedStep {
    pub kind: ChangeKind,
    pub author_name: String,
    pub author_email: String,
    pub message: String,
    pub timestamp: u64,
    pub tag: Option<String>,
    pub files: Files,
}

/// Capture `count` distinct real plugin state blobs through `km-host`.
pub fn capture_plugin_states(
    helper_path: &Path,
    plugin_path: &Path,
    count: usize,
) -> Result<(String, Vec<Vec<u8>>), String> {
    let mut helper = HelperClient::spawn(helper_path)
        .map_err(|e| format!("starting {}: {e}", helper_path.display()))?;
    let format = match plugin_path.extension().and_then(|e| e.to_str()) {
        Some("clap") => Format::Clap,
        Some("vst3") => Format::Vst3,
        Some("lv2") => Format::Lv2,
        _ => {
            return Err(format!(
                "{}: expected .clap, .vst3 or .lv2",
                plugin_path.display()
            ));
        }
    };
    let (reply, _) = helper
        .request(
            Request::Load {
                format,
                path: plugin_path.to_path_buf(),
                plugin_id: String::new(),
            },
            &[],
        )
        .map_err(|e| format!("loading {}: {e}", plugin_path.display()))?;
    let key = match reply {
        Reply::Loaded(desc) => format!(
            "{}:{}",
            match format {
                Format::Clap => "clap",
                Format::Vst3 => "vst3",
                Format::Lv2 => "lv2",
            },
            desc.id
        ),
        other => return Err(format!("unexpected Load reply: {other:?}")),
    };
    let params = match helper
        .request(Request::GetParams, &[])
        .map_err(|e| format!("GetParams: {e}"))?
    {
        (Reply::Params { params }, _) => params,
        other => return Err(format!("unexpected GetParams reply: {other:?}")),
    };
    let presets = match helper
        .request(Request::Presets, &[])
        .map_err(|e| format!("Presets: {e}"))?
    {
        (Reply::Presets { presets }, _) => presets,
        _ => Vec::new(),
    };
    let (chain, fd) = Chain::create().map_err(|e| e.to_string())?;
    chain.stages[0]
        .io
        .store(0, std::sync::atomic::Ordering::Relaxed);
    chain.stages[0]
        .next
        .store(TAIL, std::sync::atomic::Ordering::Relaxed);
    helper
        .activate(48_000, 128, 0, None, fd.as_fd())
        .map_err(|e| format!("Activate: {e}"))?;

    let mut states = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 && i <= presets.len() {
            let _ = helper.request(
                Request::LoadPreset {
                    id: presets[i - 1].id.clone(),
                },
                &[],
            );
        } else if !params.is_empty() {
            let p = &params[i % params.len().min(8)];
            let t = ((i % 7) as f64 + 1.0) / 8.0;
            let value = p.min + t * (p.max - p.min);
            let ev = Event {
                kind: EV_PARAM,
                id: p.id,
                value,
                ..Event::default()
            };
            // SAFETY: chain is idle between cycles.
            unsafe {
                write_transport(
                    &chain,
                    Transport {
                        frames: 128,
                        tempo: 120.0,
                        sig_num: 4,
                        sig_den: 4,
                        ..Transport::default()
                    },
                );
                write_events(&chain, 0, &[ev]);
            }
            let cycle = (i + 1) as u32;
            start_cycle(&chain, cycle, 0);
            let _ = finish_cycle(
                &chain,
                cycle,
                Duration::ZERO,
                Some(Instant::now() + Duration::from_secs(2)),
            );
        }
        let state = match helper
            .request(Request::GetState, &[])
            .map_err(|e| format!("GetState: {e}"))?
        {
            (Reply::State, blob) => blob,
            other => return Err(format!("unexpected GetState reply: {other:?}")),
        };
        states.push(state);
    }
    Ok((key, states))
}

fn author_identity(author: &Author) -> (String, String) {
    match author {
        Author::User => ("You".into(), "you@kapellmeister.invalid".into()),
        Author::Agent(name) => (
            name.clone(),
            format!("{}@agents.kapellmeister.invalid", name.to_lowercase()),
        ),
        Author::Api => ("API".into(), "api@kapellmeister.invalid".into()),
        Author::Mcp => ("MCP".into(), "mcp@kapellmeister.invalid".into()),
        Author::Osc => ("OSC".into(), "osc@kapellmeister.invalid".into()),
    }
}

fn pattern(seed: usize, count: usize, root: u8) -> Vec<NoteSpec> {
    (0..count)
        .map(|i| NoteSpec {
            start: (i as u32) * 240,
            len: 200,
            pitch: root + ((seed + i * 3) % 12) as u8,
            vel: Some(70 + ((seed * 7 + i * 11) % 50) as u8),
            prob: Some(if i % 4 == 3 { 0.75 } else { 1.0 }),
            ratchet: Some(if i % 8 == 7 { 2 } else { 1 }),
            cond: None,
        })
        .collect()
}

/// Replay a seeded two-hour jam (`steps` commits, ~2.5 s/commit at 120 BPM)
/// through `apply_tx` and materialize each step as folder files.
pub fn replay_jam(
    plugin_key: &str,
    plugin_states: &[Vec<u8>],
    steps: usize,
) -> Result<Vec<LandedStep>, String> {
    let mut session = Session::default();
    let mut state_idx = [0usize; 3];
    let pick_states = |idx: &[usize; 3]| -> Vec<Seed> {
        if plugin_states.is_empty() {
            return Vec::new();
        }
        [1u32, 2, 3]
            .into_iter()
            .enumerate()
            .map(|(i, tid)| {
                let blob = plugin_states[idx[i] % plugin_states.len()].clone();
                (
                    SlotKey::Instrument {
                        track: TrackId(tid),
                    },
                    plugin_key.to_owned(),
                    blob,
                )
            })
            .collect()
    };

    let base_ts = 1_796_900_000u64;
    let mut landed = Vec::with_capacity(steps);

    let setup_cmds = vec![
        Command::AddTrack {
            name: "Drums".into(),
            role: Some(Role::Drums),
        },
        Command::AddTrack {
            name: "Bass".into(),
            role: Some(Role::Bass),
        },
        Command::AddTrack {
            name: "Chords".into(),
            role: Some(Role::Chords),
        },
        Command::AddTrack {
            name: "Lead".into(),
            role: Some(Role::Lead),
        },
        Command::SetInstrument {
            track: TrackId(1),
            plugin: Some(plugin_key.to_owned()),
        },
        Command::SetInstrument {
            track: TrackId(2),
            plugin: Some(plugin_key.to_owned()),
        },
        Command::SetInstrument {
            track: TrackId(3),
            plugin: Some(plugin_key.to_owned()),
        },
        Command::SetOwner {
            track: TrackId(0),
            owner: Some("Drums".into()),
        },
        Command::SetOwner {
            track: TrackId(1),
            owner: Some("Bass".into()),
        },
        Command::SetOwner {
            track: TrackId(2),
            owner: Some("Chords".into()),
        },
        Command::SetOwner {
            track: TrackId(3),
            owner: Some("Lead".into()),
        },
        Command::SetBrief {
            text: "120 BPM driving melodic techno jam, warm bass and evolving lead.".into(),
        },
        Command::AddClip {
            track: TrackId(0),
            name: Some("Kit A".into()),
            bars: Some(2),
            notes: Some(pattern(0, 16, 36)),
            launch: Some(true),
        },
        Command::AddClip {
            track: TrackId(1),
            name: Some("Bass A".into()),
            bars: Some(2),
            notes: Some(pattern(1, 16, 36)),
            launch: Some(true),
        },
        Command::AddClip {
            track: TrackId(2),
            name: Some("Pad A".into()),
            bars: Some(2),
            notes: Some(pattern(2, 12, 48)),
            launch: Some(true),
        },
        Command::AddClip {
            track: TrackId(3),
            name: Some("Lead A".into()),
            bars: Some(2),
            notes: Some(pattern(3, 16, 60)),
            launch: Some(true),
        },
        Command::AddScene {
            name: "Section 1".into(),
        },
        Command::SetSceneClip {
            scene: SceneId(8),
            track: TrackId(0),
            clip: Some(ClipId(4)),
        },
        Command::SetSceneClip {
            scene: SceneId(8),
            track: TrackId(1),
            clip: Some(ClipId(5)),
        },
        Command::SetSceneClip {
            scene: SceneId(8),
            track: TrackId(2),
            clip: Some(ClipId(6)),
        },
        Command::SetSceneClip {
            scene: SceneId(8),
            track: TrackId(3),
            clip: Some(ClipId(7)),
        },
        Command::AppendSection {
            scene: SceneId(8),
            bars: 16,
        },
    ];
    let init_tx = Transaction {
        author: Author::User,
        label: "Start two-hour jam".into(),
        at: At::Now,
        cmds: setup_cmds,
    };
    session = apply_tx(session, &init_tx, 0)
        .map_err(|r| format!("setup tx refused: {r:?}"))?
        .session;
    let (author_name, author_email) = author_identity(&init_tx.author);
    landed.push(LandedStep {
        kind: ChangeKind::Clip,
        author_name,
        author_email,
        message: "Start two-hour jam".into(),
        timestamp: base_ts,
        tag: Some("cp-0".into()),
        files: files(&Content::of(
            &session.project,
            &session.perf,
            pick_states(&state_idx),
        ))?,
    });

    let mut track_clips: [Vec<ClipId>; 4] = [
        vec![ClipId(4)],
        vec![ClipId(5)],
        vec![ClipId(6)],
        vec![ClipId(7)],
    ];
    let mut checkpoints = 1usize;

    for step in 1..steps {
        let ts = base_ts + (step as u64) * 7200 / (steps as u64).max(1);
        let t_idx = step % 4;
        let track = TrackId(t_idx as u32);
        let player = ["Drums", "Bass", "Chords", "Lead"][t_idx];
        let kind = if step % 32 == 0 {
            ChangeKind::Checkpoint
        } else if step % 8 == 0 {
            ChangeKind::State
        } else if step % 3 == 0 {
            ChangeKind::Clip
        } else {
            ChangeKind::Small
        };

        if kind == ChangeKind::State {
            let slot = (step / 8) % 3;
            state_idx[slot] += 1;
            let f = files(&Content::of(
                &session.project,
                &session.perf,
                pick_states(&state_idx),
            ))?;
            landed.push(LandedStep {
                kind: ChangeKind::State,
                author_name: "You".into(),
                author_email: "you@kapellmeister.invalid".into(),
                message: format!("Set {} sound", ["Bass", "Chords", "Lead"][slot]),
                timestamp: ts,
                tag: None,
                files: f,
            });
            continue;
        }

        let (author, label, cmd) = match kind {
            ChangeKind::Checkpoint => {
                let scene = SceneId(8);
                (
                    Author::Agent("Producer".into()),
                    format!("Checkpoint {checkpoints}"),
                    Command::AppendSection { scene, bars: 8 },
                )
            }
            ChangeKind::Clip if step % 9 == 0 && track_clips[t_idx].len() < 12 => (
                Author::Agent(player.into()),
                format!("Compose {player} variation"),
                Command::AddClip {
                    track,
                    name: Some(format!("{player} v{}", track_clips[t_idx].len() + 1)),
                    bars: Some(2),
                    notes: Some(pattern(step, 16, 36 + (t_idx as u8) * 12)),
                    launch: Some(true),
                },
            ),
            ChangeKind::Clip => {
                let clip = *track_clips[t_idx].last().unwrap();
                if step % 2 == 0 {
                    (
                        Author::Agent(player.into()),
                        format!("Rewrite {player} phrase"),
                        Command::WriteNotes {
                            clip,
                            notes: pattern(step, 16, 36 + (t_idx as u8) * 12),
                        },
                    )
                } else {
                    (
                        Author::Agent(player.into()),
                        format!("Automate {player}"),
                        Command::SetAutomation {
                            allow_tail: false,
                            clip,
                            target: ParamTarget {
                                insert: None,
                                id: 1,
                            },
                            points: vec![
                                kapellmeister::model::AutoPoint {
                                    tick: 0,
                                    value: ((step % 10) as f64) / 10.0,
                                },
                                kapellmeister::model::AutoPoint {
                                    tick: 960,
                                    value: (((step + 5) % 10) as f64) / 10.0,
                                },
                            ],
                        },
                    )
                }
            }
            ChangeKind::Small => match step % 4 {
                0 => (
                    Author::User,
                    format!("Mix {player}"),
                    Command::SetMix {
                        track,
                        gain: Some(0.6 + ((step % 5) as f32) * 0.1),
                        pan: Some((((step % 7) as f32) - 3.0) / 4.0),
                        mute: None,
                        solo: None,
                    },
                ),
                1 => {
                    let clip = *track_clips[t_idx].last().unwrap();
                    let note_id = session
                        .project
                        .clip(clip)
                        .and_then(|(_, c)| c.notes.first().map(|n| n.id))
                        .unwrap_or(1);
                    (
                        Author::Agent(player.into()),
                        format!("Accent {player}"),
                        Command::EditNotes {
                            clip,
                            ids: vec![note_id],
                            len: None,
                            vel: Some(60 + ((step * 5) % 64) as u8),
                            prob: None,
                            ratchet: None,
                            cond: None,
                        },
                    )
                }
                2 => (
                    Author::Agent("Producer".into()),
                    "Adjust tempo".into(),
                    Command::SetTempo {
                        bpm: 118.0 + ((step % 9) as f64) * 0.5,
                    },
                ),
                _ => {
                    let clip = *track_clips[t_idx].last().unwrap();
                    (
                        Author::Agent(player.into()),
                        format!("Launch {player}"),
                        Command::LaunchClip { clip },
                    )
                }
            },
            ChangeKind::State => unreachable!(),
        };

        let tx = Transaction {
            author: author.clone(),
            label: label.clone(),
            at: At::Now,
            cmds: vec![cmd],
        };
        let applied = apply_tx(session, &tx, 0)
            .map_err(|r| format!("step {step} ({label}) refused: {r:?}"))?;
        session = applied.session;
        for created in applied.created {
            if let kapellmeister::command::Created::Clip(cid) = created {
                track_clips[t_idx].push(cid);
            }
        }
        let tag = (kind == ChangeKind::Checkpoint).then(|| {
            let t = format!("cp-{checkpoints}");
            checkpoints += 1;
            t
        });
        let (author_name, author_email) = author_identity(&author);
        landed.push(LandedStep {
            kind,
            author_name,
            author_email,
            message: label,
            timestamp: ts,
            tag,
            files: files(&Content::of(
                &session.project,
                &session.perf,
                pick_states(&state_idx),
            ))?,
        });
    }
    Ok(landed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaying_a_jam_succeeds_and_produces_all_four_kinds() {
        let blobs = vec![vec![1, 2, 3, 4], vec![5, 6, 7, 8]];
        let steps = replay_jam("clap:test.synth", &blobs, 40).unwrap();
        assert_eq!(steps.len(), 40);
        for kind in ChangeKind::ALL {
            assert!(
                steps.iter().any(|s| s.kind == kind),
                "missing kind {kind:?}"
            );
        }
    }
}
