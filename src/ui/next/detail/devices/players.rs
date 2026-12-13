//! Which player last changed the displayed knob, or will change it at the bar.
use super::Place;
use crate::{
    conductor::View,
    model::{Project, Track},
};
use km_ipc::wire::ParamInfo;
use std::time::Instant;

/// An upcoming edit belongs to one parameter, even when several authors
/// have changes queued for the same bar.
pub(super) fn hint<'a>(
    view: &'a View,
    shown: &Track,
    place: Place,
    tick: f64,
    param: &ParamInfo,
    now: Instant,
) -> Option<String> {
    let configured = |project: &'a Project| {
        let track = project.track(shown.id)?;
        let (values, players) = match place {
            Place::Instrument(_) => {
                let slot = track.instrument.as_ref()?;
                if slot.instance() != shown.instrument.as_ref()?.instance() {
                    return None;
                }
                (&slot.params, &slot.knob_players)
            }
            Place::Insert(insert) => {
                let slot = track.inserts.iter().find(|i| i.id == insert)?;
                let original = shown.inserts.iter().find(|i| i.id == insert)?;
                if slot.instance() != original.instance() {
                    return None;
                }
                (&slot.params, &slot.knob_players)
            }
        };
        Some((values.get(&param.id).copied(), players.get(param.id)))
    };
    let (value, last) = configured(view.project_at(tick))?;
    if let Some(up) = &view.upcoming
        && let Some((next, Some((name, _)))) = configured(&up.project)
        && next != value
    {
        let bar = view
            .session
            .project
            .bars(&view.session.perf)
            .bar_of(up.landing_bar)
            + 1;
        return Some(format!("{name}, bar {bar}"));
    }
    let (name, at) = last?;
    let seconds = now.saturating_duration_since(at).as_secs();
    let age = match seconds {
        0 => "just now".to_owned(),
        1..60 => format!("{seconds} s ago"),
        60..3600 => format!("{} min ago", seconds / 60),
        _ => format!("{} h ago", seconds / 3600),
    };
    Some(format!("{name} changed {}, {age}", param.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{At, Author, Command, Transaction},
        model::{StripRef, TrackId},
        tests::engine_tests::p19::{conducted_with, send},
    };
    use std::time::Duration;
    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn each_knob_credits_its_own_player_across_the_bar() {
        let (handle, insert, synth, fx) = conducted_with(Box::new(|_| true));
        let track = TrackId(0);
        let change = |author, at, command| {
            handle.submit(Transaction {
                author,
                label: "Knob".into(),
                at,
                cmds: vec![command],
            })
        };
        let gain = |value| Command::SetParam {
            track,
            plugin: synth.plugin.clone(),
            id: 9,
            value,
        };
        let drive = |value| Command::SetInsertParam {
            insert,
            id: 1,
            value,
        };
        let hints = |view: &View, tick| {
            let track = view.session.project.track(track).unwrap();
            let now = Instant::now();
            [
                hint(
                    view,
                    track,
                    Place::Instrument(track.id),
                    tick,
                    &synth.info[0],
                    now,
                ),
                hint(view, track, Place::Insert(insert), tick, &fx.info[0], now),
            ]
        };

        send(&handle, vec![Command::Play]).unwrap();
        handle.shared().clock.set(true, 1000.0);
        let first = change(Author::Agent("Bassist".into()), At::NextBar, drive(60.0));
        let second = change(Author::Api, At::NextBar, gain(40.0));
        send(&handle, Vec::new()).unwrap();
        let queued = [None, Some("Bassist, bar 2".into())];
        assert_eq!(hints(&handle.view(), 1000.0), queued);

        handle.shared().clock.set(true, 3648.0);
        first.recv_timeout(WAIT).unwrap().unwrap();
        second.recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(hints(&handle.view(), 3648.0), queued);

        // The bank is at 25 even though the project has no override. Setting
        // that value now cancels the queued 40 without earning a ring.
        change(Author::Agent("Keys".into()), At::Now, gain(25.0))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        assert_eq!(hints(&handle.view(), 3648.0), queued);
        change(Author::Agent("Producer".into()), At::Now, gain(75.0))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        let view = handle.view();
        let [Some(now), later] = hints(&view, 3648.0) else {
            panic!("no player on the sounding gain")
        };
        assert!(now.starts_with("Producer changed"));
        assert_eq!(later, queued[1]);
        let [Some(now), Some(landed)] = hints(&view, 3840.0) else {
            panic!("lost a player at landing")
        };
        assert!(now.starts_with("Producer changed"));
        assert!(landed.starts_with("Bassist changed"));

        // The immediate change to 60 is audible first, even though the
        // prepared project already contains the same value.
        change(Author::Agent("Keys".into()), At::Now, drive(60.0))
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        let view = handle.view();
        let owner = |project: &Project| {
            let slot = project.insert(insert).unwrap().2;
            slot.knob_players
                .get(1)
                .map(|(name, at)| (name.to_owned(), at))
        };
        let sounding = owner(view.project_at(3648.0)).unwrap();
        assert_eq!(sounding.0, "Keys");
        assert_eq!(owner(view.project_at(3840.0)), Some(sounding.clone()));
        handle.shared().clock.set(true, 3840.0);
        send(&handle, vec![Command::Stop]).unwrap();
        handle.undo().recv_timeout(WAIT).unwrap().unwrap();
        handle.redo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(owner(&handle.view().session.project), Some(sounding));
    }

    #[test]
    fn undoing_a_drag_never_credits_the_player_who_changed_it_during_the_press() {
        let (handle, insert, synth, _) = conducted_with(Box::new(|_| true));
        let track = TrackId(0);
        let gain = |value| Command::SetParam {
            track,
            plugin: synth.plugin.clone(),
            id: 9,
            value,
        };
        let drive = |value| Command::SetInsertParam {
            insert,
            id: 1,
            value,
        };
        handle
            .submit(Transaction {
                author: Author::Agent("Keys".into()),
                label: "Knobs".into(),
                at: At::Now,
                cmds: vec![gain(60.0), drive(60.0)],
            })
            .recv_timeout(WAIT)
            .unwrap()
            .unwrap();
        handle.user_edit("Gain", gain(80.0), Some(25.0));
        handle.user_edit("Drive", drive(80.0), Some(50.0));
        handle.undo().recv_timeout(WAIT).unwrap().unwrap();
        let view = handle.view();
        let effect = view.session.project.insert(insert).unwrap().2;
        assert_eq!(effect.params[&1], 50.0);
        assert!(effect.knob_players.get(1).is_none());
        handle.undo().recv_timeout(WAIT).unwrap().unwrap();
        let view = handle.view();
        let instrument = view.session.project.instrument(track).unwrap();
        assert_eq!(instrument.params[&9], 25.0);
        assert!(instrument.knob_players.get(9).is_none());
    }

    #[test]
    fn the_credit_follows_the_original_device_through_undo_only() {
        let (handle, insert, _, fx) = conducted_with(Box::new(|_| true));
        let drive = |value| Command::SetInsertParam {
            insert,
            id: 1,
            value,
        };
        let change = |value| {
            handle
                .submit(Transaction {
                    author: Author::Agent("Keys".into()),
                    label: "Drive".into(),
                    at: At::Now,
                    cmds: vec![drive(value)],
                })
                .recv_timeout(WAIT)
                .unwrap()
        };
        change(70.0).unwrap();
        let current = handle.view();
        let project = &current.session.project;
        let last = |project: &Project| {
            project
                .insert(insert)?
                .2
                .knob_players
                .get(1)
                .map(|(name, at)| (name.to_owned(), at))
        };
        let credit = last(project).unwrap();
        assert_eq!(credit.0, "Keys");

        let track = TrackId(0);
        let param = ParamInfo {
            name: "Drive".into(),
            ..fx.info[0].clone()
        };
        let description = |shown, seconds| {
            hint(
                &current,
                shown,
                Place::Insert(insert),
                0.0,
                &param,
                credit.1 + Duration::from_secs(seconds),
            )
        };
        for (seconds, age) in [
            (0, "just now"),
            (12, "12 s ago"),
            (121, "2 min ago"),
            (7200, "2 h ago"),
        ] {
            assert_eq!(
                description(project.track(track).unwrap(), seconds),
                Some(format!("Keys changed Drive, {age}"))
            );
        }
        let raw = serde_json::to_string(project).unwrap();
        assert!(!raw.contains("Keys"));
        let loaded: Project = serde_json::from_str(&raw).unwrap();
        assert_eq!(project, &loaded);
        assert_eq!(last(&loaded), None);
        assert!(description(loaded.track(track).unwrap(), 12).is_none());

        // A refusal and a no-op leave even the original timestamp alone.
        assert!(change(125.0).is_err());
        let owner = || last(&handle.view().session.project);
        send(&handle, vec![drive(70.0)]).unwrap();
        assert_eq!(owner(), Some(credit.clone()));
        send(&handle, vec![drive(80.0)]).unwrap();
        assert_eq!(owner(), None);
        handle.undo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(owner(), Some(credit.clone()));
        send(&handle, vec![Command::RemoveInsert { insert }]).unwrap();
        handle.undo().recv_timeout(WAIT).unwrap().unwrap();
        assert_eq!(owner(), Some(credit));

        let strip = StripRef::Track { track };
        let add = Command::AddInsert {
            strip,
            plugin: fx.plugin.clone(),
            at: None,
        };
        send(&handle, vec![Command::RemoveInsert { insert }, add]).unwrap();
        let replaced = handle.view();
        let effect = &replaced.session.project.inserts(strip).unwrap()[0];
        assert!(effect.knob_players.get(1).is_none());
    }
}
