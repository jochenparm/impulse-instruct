use super::*;
use crate::model::{ClipId, TrackId};
use egui::Modifiers;

fn ask(text: &str) -> Result<Ask, String> {
    parse(text, Selection::None)
}

#[test]
fn distinguishes_commands_actions_and_conversation() {
    assert_eq!(ask("play"), Ok(Ask::Command(Command::Play)));
    assert_eq!(
        ask("/set_tempo {\"bpm\":95}"),
        Ok(Ask::Command(Command::SetTempo { bpm: 95.0 }))
    );
    assert_eq!(
        ask("set tempo bpm=95"),
        Ok(Ask::Command(Command::SetTempo { bpm: 95.0 }))
    );
    assert_eq!(ask("undo"), Ok(Ask::Action(Action::Undo)));
    assert_eq!(ask("/Stage"), Ok(Ask::Action(Action::Show(View::Stage))));
    assert_eq!(ask(" checkpoint "), Ok(Ask::Action(Action::Checkpoint)));
    for request in [
        "play some jazz",
        "undo the drums",
        "add track",
        "make it darker",
    ] {
        assert_eq!(ask(request), Ok(Ask::Producer(request.into())));
    }
}

#[test]
fn a_slash_turns_mistakes_into_reasons() {
    assert!(ask("/play some jazz").unwrap_err().contains("key=value"));
    assert_eq!(ask("/missing"), Err("unknown command missing".into()));
    assert_eq!(ask("/undo twice"), Err("undo takes no arguments".into()));
    assert!(ask("/set_tempo").is_err());
    assert!(ask("/set_tempo bpm=fast").is_err());
}

#[test]
fn string_arguments_need_no_quotes_and_quotes_keep_spaces() {
    let track = |name: &str| Command::AddTrack {
        name: name.into(),
        role: None,
    };
    assert_eq!(ask("/add_track name=808"), Ok(Ask::Command(track("808"))));
    assert_eq!(
        ask("add track name=\"Lead synth\""),
        Ok(Ask::Command(track("Lead synth")))
    );
    assert_eq!(
        tokens(r#"a=1 notes=[{"start": 0}, {"start": 1}] b="x y""#),
        ["a=1", r#"notes=[{"start": 0}, {"start": 1}]"#, r#"b="x y""#]
    );
}

#[test]
fn a_missing_track_or_clip_comes_from_the_selection() {
    let clip = Selection::Clip(TrackId(2), ClipId(5));
    assert_eq!(
        parse("remove track", Selection::Track(TrackId(3))),
        Ok(Ask::Command(Command::RemoveTrack { track: TrackId(3) }))
    );
    assert_eq!(
        parse("/remove_clip", clip),
        Ok(Ask::Command(Command::RemoveClip { clip: ClipId(5) }))
    );
    assert_eq!(
        parse("remove track track=1", clip),
        Ok(Ask::Command(Command::RemoveTrack { track: TrackId(1) }))
    );
    // An optional track is never guessed: recording disarms.
    assert_eq!(
        parse("record", clip),
        Ok(Ask::Command(Command::Record { track: None }))
    );
}

#[test]
fn unquoted_null_clears_a_field_that_may_be_empty() {
    let owner = |owner: Option<&str>| {
        Ok(Ask::Command(Command::SetOwner {
            track: TrackId(0),
            owner: owner.map(str::to_string),
        }))
    };
    assert_eq!(ask("/set_owner track=0 owner=null"), owner(None));
    assert_eq!(
        ask("/set_owner track=0 owner=\"null\""),
        owner(Some("null"))
    );
    assert_eq!(ask("/set_owner track=0 owner=Keys"), owner(Some("Keys")));
    // A name that cannot be empty keeps null as its text.
    assert_eq!(
        ask("/add_track name=null"),
        Ok(Ask::Command(Command::AddTrack {
            name: "null".into(),
            role: None
        }))
    );
}

#[test]
fn a_request_shows_how_its_own_turn_ended() {
    let line = |who, text: &str| crate::agent::Line {
        who,
        text: text.into(),
    };
    let reply = line(Who::Producer, "Darker it is.");
    let applied = line(Who::Note, "Applied as one step (1 change).");
    assert_eq!(
        outcome(&(true, vec![reply.clone(), applied.clone()])),
        "Darker it is."
    );
    assert_eq!(
        outcome(&(true, vec![applied])),
        "Applied as one step (1 change)."
    );
    // A refusal or cancel is not hidden behind what the Producer said first.
    let refused = line(Who::Note, "Not applied: track 3 is locked.");
    assert_eq!(
        outcome(&(false, vec![reply.clone(), refused])),
        "Not applied: track 3 is locked."
    );
    assert_eq!(outcome(&(false, vec![reply])), "Darker it is.");
    assert_eq!(outcome(&(true, vec![])), "The Producer said nothing");
}

/// A line on a real conductor and a Producer without replies. Each
/// submission runs through the line, then a held channel takes the place
/// of what it would hear, so the test decides when its completion arrives.
struct Held {
    line: Line,
    space: Workspace,
    /// The project the window shows, which the conductor may have replaced.
    epoch: u64,
    ctx: egui::Context,
    _clock: crate::conductor::ClockPorts,
}

impl Held {
    fn new() -> Self {
        use crate::{agent, api::EngineApi, command::Session, conductor};
        let (handle, clock, _thread) = conductor::spawn(Session::default(), Box::new(|_| true));
        let engine = EngineApi::default();
        let data = std::env::temp_dir().join(format!("km-ask-line-{}", std::process::id()));
        let agent = agent::spawn_with(
            handle.clone(),
            engine.registry.clone(),
            agent::scripted_models(vec![], vec![]),
            agent::outside::Outside::new(None, data).without_provider(),
        );
        let space = Workspace {
            band: Default::default(),
            handle,
            engine,
            agent,
            selection: Default::default(),
            groups: Default::default(),
            clipboard: Default::default(),
            gallery: Default::default(),
            studio: Default::default(),
            timeline: Default::default(),
            browser: Default::default(),
            editors: Default::default(),
            devices: Default::default(),
        };
        Self {
            line: Line::default(),
            epoch: space.handle.view().epoch(),
            space,
            ctx: egui::Context::default(),
            _clock: clock,
        }
    }

    /// The window follows the project the conductor has open, as `Shell` does.
    fn reopen(&mut self) {
        self.line = self.line.reopened();
        self.epoch = self.space.handle.view().epoch();
    }

    /// Another project is opened in the conductor; the window shows it
    /// from its next frame on.
    fn open(&self) {
        let open = self.space.handle.open(
            crate::command::Session::default(),
            vec![],
            Author::Api,
            "Open another",
        );
        open.recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
    }

    fn submit(&mut self, text: &str) -> Option<Action> {
        self.line.text = text.into();
        self.line.run(parse(text, Selection::None), &self.space)
    }

    fn command(&mut self, text: &str) -> crossbeam_channel::Sender<Result<Done, Refusal>> {
        self.submit(text);
        let (release, held) = crossbeam_channel::bounded(1);
        self.line.sent = Some(held);
        release
    }

    fn request(&mut self, text: &str) -> crossbeam_channel::Sender<Answer> {
        self.line.text = text.into();
        self.line.run(Ok(Ask::Producer(text.into())), &self.space);
        let (release, held) = crossbeam_channel::bounded(1);
        self.line.asked = Some(Asked {
            answer: held,
            cancel: Default::default(),
        });
        release
    }

    /// A clip handed over; the test decides how it is heard.
    fn clip(&mut self) -> crossbeam_channel::Sender<Result<Asked, String>> {
        let (hear, heard) = crossbeam_channel::bounded(1);
        self.line.hand_over(heard);
        hear
    }

    /// A clip handed over and heard as a request, whose answer the test sends.
    fn spoken(&mut self) -> crossbeam_channel::Sender<Answer> {
        let (reply, answer) = crossbeam_channel::bounded(1);
        let asked = Asked {
            answer,
            cancel: Default::default(),
        };
        self.clip().send(Ok(asked)).unwrap();
        reply
    }

    /// Return pressed in the focused line with `modifiers` held, all of
    /// them let go again by the end of that frame.
    fn press_return(&mut self, modifiers: Modifiers) {
        let Self {
            line,
            space,
            ctx,
            epoch,
            ..
        } = self;
        let mut draw = |events| {
            let raw = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                line.show(ui, space, *epoch);
            });
            out.textures_delta.clear();
        };
        draw(vec![]);
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("ask.input")));
        let key = |pressed| egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        draw(vec![key(true), key(false)]);
    }

    /// What the line shows in a frame: its error or its status.
    fn shown(&mut self) -> Option<String> {
        self.shown_as().map(|(_, label)| label)
    }

    /// The same, with the id it shows as.
    fn shown_as(&mut self) -> Option<(String, String)> {
        let Self {
            line,
            space,
            ctx,
            epoch,
            ..
        } = self;
        ctx.enable_accesskit();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            line.show(ui, space, *epoch);
        });
        out.textures_delta.clear();
        let tree = probe::snapshot(0, 1.0, &out.platform_output.accesskit_update.unwrap());
        let mut shown = tree.nodes.into_iter().filter(|n| {
            matches!(
                n.id.as_deref(),
                Some("ask.error" | "ask.status" | "ask.talk.error")
            )
        });
        let node = shown.next();
        assert!(shown.next().is_none(), "an error and a status at once");
        node.and_then(|n| Some((n.id?, n.label?)))
    }
}

fn said(text: &str) -> Answer {
    let line = crate::agent::Line {
        who: Who::Producer,
        text: text.into(),
    };
    (true, vec![line])
}

#[test]
fn a_late_refusal_never_covers_a_later_request() {
    let mut held = Held::new();
    let refusal = held.command("/remove_track track=999");
    let answer = held.request("make it darker");
    let _ = refusal.send(Err(Refusal::NoTrack(crate::model::TrackId(999))));
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    answer.send(said("Darker it is.")).unwrap();
    assert_eq!(held.shown().as_deref(), Some("Darker it is."));
}

#[test]
fn a_late_answer_never_covers_a_later_command() {
    let mut held = Held::new();
    let answer = held.request("make it darker");
    let refusal = held.command("/remove_track track=999");
    let _ = answer.send(said("Darker it is."));
    assert_eq!(held.shown(), None);
    let why = Refusal::NoTrack(crate::model::TrackId(999));
    refusal.send(Err(why.clone())).unwrap();
    assert_eq!(held.shown(), Some(why.to_string()));
}

#[test]
fn a_late_refusal_never_covers_a_later_mistake() {
    let mut held = Held::new();
    let refusal = held.command("/remove_track track=999");
    assert_eq!(held.submit("/not_a_command"), None);
    let _ = refusal.send(Err(Refusal::NoTrack(crate::model::TrackId(999))));
    assert_eq!(
        held.shown().as_deref(),
        Some("unknown command not_a_command")
    );
}

#[test]
fn a_typed_outcome_replaces_a_microphone_error() {
    let mut held = Held::new();
    held.line.talk.error = "No microphone: none here".into();
    assert_eq!(held.shown().as_deref(), Some("No microphone: none here"));
    let refusal = held.command("/remove_track track=999");
    let why = Refusal::NoTrack(crate::model::TrackId(999));
    refusal.send(Err(why.clone())).unwrap();
    assert_eq!(held.shown(), Some(why.to_string()));
}

const SILENT: &str = "Could not hear you: the clip is silent.";
const BEFORE: &str = "What you said was for the project before; say it again.";

fn refused(why: &str) -> Answer {
    let line = crate::agent::Line {
        who: Who::Note,
        text: why.into(),
    };
    (false, vec![line])
}

#[test]
fn the_project_opened_next_shows_only_why_what_was_said_before_was_not_taken() {
    let mut held = Held::new();
    // Said in the project before; another one opened while it was heard.
    let late = held.clip();
    held.reopen();
    late.send(Err(BEFORE.into())).unwrap();
    assert_eq!(held.shown_as(), Some(("ask.error".into(), BEFORE.into())));

    // Heard as a request just before: nothing of it shows but its refusal.
    let hear = held.clip();
    held.reopen();
    let (reply, answer) = crossbeam_channel::bounded(1);
    let asked = Asked {
        answer,
        cancel: Default::default(),
    };
    hear.send(Ok(asked)).unwrap();
    assert_eq!(held.shown(), None);
    reply.send(refused(BEFORE)).unwrap();
    assert_eq!(held.shown_as(), Some(("ask.error".into(), BEFORE.into())));

    // A spoken request that landed there, or a typed one, shows nothing.
    let reply = held.spoken();
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    held.reopen();
    assert_eq!(held.shown(), None);
    reply.send(said("Brighter it is.")).unwrap();
    assert_eq!(held.shown(), None);
    let answer = held.request("make it darker");
    held.reopen();
    let _ = answer.send(refused("Not applied: another project is open."));
    assert_eq!(held.shown(), None);
}

#[test]
fn a_refusal_taken_by_the_last_frame_of_the_project_before_shows_in_the_next() {
    // A clip refused because another project opened, its refusal taken by
    // the frame that still shows the project it was said in.
    let mut held = Held::new();
    let hear = held.clip();
    held.open();
    hear.send(Err(BEFORE.into())).unwrap();
    let _ = held.shown();
    held.reopen();
    assert_eq!(held.shown_as(), Some(("ask.error".into(), BEFORE.into())));
    // A spoken request ended the same way.
    let reply = held.spoken();
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    held.open();
    reply.send(refused(BEFORE)).unwrap();
    let _ = held.shown();
    held.reopen();
    assert_eq!(held.shown_as(), Some(("ask.error".into(), BEFORE.into())));
    // Unless a newer submission replaced it before the window followed.
    let hear = held.clip();
    held.open();
    hear.send(Err(BEFORE.into())).unwrap();
    let _ = held.shown();
    let refusal = held.command("/remove_track track=999");
    refusal
        .send(Err(Refusal::NoTrack(crate::model::TrackId(999))))
        .unwrap();
    let _ = held.shown();
    held.reopen();
    assert_eq!(held.shown(), None);
}

#[test]
fn a_refused_clip_says_why_until_another_outcome() {
    let mut held = Held::new();
    held.clip().send(Err(SILENT.into())).unwrap();
    assert_eq!(held.shown_as(), Some(("ask.error".into(), SILENT.into())));
    let answer = held.request("make it darker");
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    answer.send(said("Darker it is.")).unwrap();
    assert_eq!(held.shown().as_deref(), Some("Darker it is."));

    // A clip refused only after a typed submission does not cover it.
    let late = held.clip();
    let refusal = held.command("/remove_track track=999");
    let _ = late.send(Err(SILENT.into()));
    let no_track = Refusal::NoTrack(crate::model::TrackId(999));
    refusal.send(Err(no_track.clone())).unwrap();
    assert_eq!(held.shown(), Some(no_track.to_string()));
}

#[test]
fn a_newer_clip_retires_what_was_shown() {
    let mut held = Held::new();
    let answer = held.request("make it darker");
    answer.send(said("Darker it is.")).unwrap();
    assert_eq!(held.shown().as_deref(), Some("Darker it is."));
    held.clip().send(Err(SILENT.into())).unwrap();
    assert_eq!(held.shown().as_deref(), Some(SILENT));
    // Heard as a request, the clip is followed like a typed one.
    let reply = held.spoken();
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    reply.send(said("Brighter it is.")).unwrap();
    assert_eq!(
        held.shown_as(),
        Some(("ask.status".into(), "Brighter it is.".into()))
    );
}

#[test]
fn a_tap_of_the_talk_key_too_short_to_be_meant_keeps_the_request_and_its_stop() {
    let mut held = Held::new();
    let reply = held.request("make it darker");
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    // About 100 ms: the agent ignores a clip this short.
    let clip = |samples| Recording {
        sample_rate: 16_000,
        samples: vec![0.1; samples],
    };
    let epoch = held.space.handle.view().epoch();
    held.line.spoke(&held.space.agent, epoch, clip(1_600));
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    assert!(
        held.line.asked.is_some(),
        "Stop no longer reaches the request"
    );
    reply.send(said("Darker it is.")).unwrap();
    assert_eq!(held.shown().as_deref(), Some("Darker it is."));
    // A clip long enough is the newest submission.
    let reply = held.request("make it brighter");
    held.line.spoke(&held.space.agent, epoch, clip(16_000));
    assert!(held.line.asked.is_none() && held.line.heard.is_some());
    let _ = reply.send(said("Brighter it is."));
}

#[test]
fn a_clip_handed_over_drops_what_older_submissions_still_send() {
    let mut held = Held::new();
    // A typed command's late refusal never covers the clip's.
    let refusal = held.command("/remove_track track=999");
    held.clip().send(Err(SILENT.into())).unwrap();
    assert_eq!(held.shown().as_deref(), Some(SILENT));
    let _ = refusal.send(Err(Refusal::NoTrack(crate::model::TrackId(999))));
    assert_eq!(held.shown().as_deref(), Some(SILENT));
    // Nor does a typed request's late answer stay once a clip is heard.
    let answer = held.request("make it darker");
    let reply = held.spoken();
    let _ = answer.send(said("Darker it is."));
    assert_eq!(held.shown().as_deref(), Some("The Producer is working"));
    reply.send(said("Brighter it is.")).unwrap();
    assert_eq!(held.shown().as_deref(), Some("Brighter it is."));
}

#[test]
fn shift_on_the_return_itself_asks_the_producer_even_for_a_command() {
    let mut held = Held::new();
    held.line.text = "play".into();
    held.press_return(Modifiers::SHIFT);
    assert!(held.line.asked.is_some(), "the Producer was not asked");
    assert!(held.line.sent.is_none(), "the command ran");
    // Without Shift the same words run as the command.
    let mut held = Held::new();
    held.line.text = "play".into();
    held.press_return(Modifiers::NONE);
    assert!(held.line.sent.is_some() && held.line.asked.is_none());
}

#[test]
fn a_view_switch_leaves_the_pending_outcome() {
    let mut held = Held::new();
    let answer = held.request("make it darker");
    assert_eq!(held.submit("/stage"), Some(Action::Show(View::Stage)));
    answer.send(said("Darker it is.")).unwrap();
    assert_eq!(held.shown().as_deref(), Some("Darker it is."));
}

#[test]
fn suggestions_list_prefix_matches_first() {
    assert_eq!(suggestions(""), Vec::<&str>::new());
    let tempo = suggestions("/set_tem");
    assert_eq!(tempo.first(), Some(&"set_tempo"));
    let track = suggestions("add tr");
    assert_eq!(track.first(), Some(&"add_track"));
    assert!(suggestions("track").iter().all(|n| n.contains("track")));
    assert!(suggestions("stage").contains(&"stage"));
    assert!(suggestions("e").len() <= SUGGESTIONS);
    assert_eq!(suggestions("set_tempo bpm=90").first(), Some(&"set_tempo"));
}
