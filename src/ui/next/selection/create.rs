//! Double-click on an empty scene slot or a free bar of a track.
use super::super::{kit, time_axis::Axis};
use crate::{
    command::{At, Author, Command, Refusal, Transaction},
    conductor::{Done, Handle},
    model::{ClipId, Project, SceneId, TrackId},
};
use egui::{Id, PointerButton, Pos2, Response};

/// Egui counts clicks across different widgets. Pair only nearby releases
/// on the same empty destination, including when both arrived in one pass.
pub(in crate::ui::next) fn double_click(
    response: &Response,
    epoch: u64,
    project: &Project,
    axis: Option<Axis>,
) -> Option<Pos2> {
    let area = response.rect;
    let key = response.id.with((
        epoch,
        project.rev,
        axis.map(|a| (a.first.to_bits(), a.span.to_bits())),
    ));
    if !kit::clicked_on(response, (key, area)) || !response.clicked_by(PointerButton::Primary) {
        return None;
    }
    let pos = response.interact_pointer_pos()?;
    // Even two adjacent pixels can belong to different destination bars.
    let key = key.with(axis.map(|a| a.containing_bar(pos.x, project.meter())));
    let press = kit::press_serial(&response.ctx);
    let time = response.ctx.input(|i| i.time);
    let options = response.ctx.options(|o| o.input_options);
    response.ctx.data_mut(|data| {
        let id = Id::unique("last empty clip click");
        type Click = (Id, u64, Pos2, f64);
        if let Some((prev, serial, at, when)) = data.get_temp::<Click>(id)
            && prev == key
            && serial + 1 == press
            && pos.distance(at) <= options.max_click_dist
            && time - when < options.max_double_click_delay
        {
            data.remove::<Click>(id);
            return Some(pos);
        }
        data.insert_temp(id, (key, press, pos, time));
        None
    })
}

#[derive(Clone, Copy)]
pub(in crate::ui::next) enum Destination {
    Unassigned,
    Slot(SceneId),
    NewScene,
    Bar(u32),
}

pub(in crate::ui::next) fn new_scene(project: &Project) -> Command {
    Command::AddScene {
        name: format!("Scene {}", project.scenes.len() + 1),
    }
}

impl Destination {
    pub(in crate::ui::next) fn scene(self, project: &Project) -> Option<SceneId> {
        match self {
            Self::Slot(id) => Some(id),
            // The clip and its row allocate consecutive IDs in one transaction.
            Self::NewScene => Some(SceneId(project.next_id + 1)),
            Self::Bar(_) | Self::Unassigned => None,
        }
    }

    pub(in crate::ui::next) fn transaction(self, project: &Project, track: TrackId) -> Transaction {
        let clip = ClipId(project.next_id);
        let mut cmds = vec![Command::AddClip {
            track,
            name: None,
            bars: None,
            notes: None,
            launch: Some(false),
        }];
        if let Some(scene) = self.scene(project) {
            if matches!(self, Self::NewScene) {
                cmds.push(new_scene(project));
            }
            cmds.push(Command::SetSceneClip {
                scene,
                track,
                clip: Some(clip),
            });
        } else if let Self::Bar(start) = self {
            let meter = project.meter();
            let len = meter.ticks_per_bar(meter.bar_of(start.into())) as u32;
            if len != project.tempo.bar_ticks() {
                cmds.push(Command::SetClipLength { clip, len });
            }
            cmds.push(Command::PlaceClip {
                clip,
                start,
                len,
                offset: None,
            });
        }
        Transaction {
            label: "Add clip".into(),
            author: Author::User,
            at: At::Now,
            cmds,
        }
    }
}

pub(in crate::ui::next) fn submit(
    handle: &Handle,
    epoch: u64,
    project: &Project,
    track: TrackId,
    dest: Destination,
) -> crossbeam_channel::Receiver<Result<Done, Refusal>> {
    let rev = project.rev;
    let next_id = project.next_id;
    handle.submit_checked(
        epoch,
        dest.transaction(project, track),
        "The clip destination changed",
        move |now| {
            now.rev == rev
                && now.next_id == next_id
                && match dest {
                    Destination::Slot(id) => {
                        now.scene(id).is_some_and(|s| !s.clips.contains_key(&track))
                    }
                    // PlaceClip checks for overlaps inside the transaction.
                    Destination::Unassigned | Destination::NewScene | Destination::Bar(_) => true,
                }
        },
    )
}

/// Reusing a clip number after Undo must not transfer a pending selection.
pub(in crate::ui::next) fn survives(p: &Project, done: &Done, id: ClipId) -> bool {
    let Some((track, clip)) = p.clip(id) else {
        return false;
    };
    let Some(original) = done.committed_tracks.iter().find(|t| t.id == track.id) else {
        return false;
    };
    // A time range can contain several placements of the same new clip.
    std::sync::Arc::ptr_eq(original, track)
        || (original
            .clips
            .iter()
            .any(|c| c.id == id && c.same_instance(clip))
            && original
                .timeline
                .iter()
                .filter(|x| x.clip == id)
                .eq(track.timeline.iter().filter(|x| x.clip == id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{Session, apply_tx},
        conductor,
        ui::next::screen_tests::{Screen, press, release},
    };
    use egui::{Rect, Sense, pos2, vec2};

    #[test]
    fn only_consecutive_clicks_create_a_clip() {
        use egui::{Event, Key, Modifiers};

        let session = Session::default();
        let slot = Rect::from_min_size(pos2(40., 50.), vec2(160., 70.));
        let other = slot.translate(vec2(0., 80.));
        let at = slot.center();
        let click = |p| [press(p), release(p)].concat();
        let escape = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        for interruption in [
            click(other.center()),
            vec![escape],
            vec![Event::WindowFocused(false), Event::WindowFocused(true)],
        ] {
            let screen = Screen::new(vec2(800., 500.));
            let draw = |events| {
                let mut fired = false;
                screen.frame(events, |ui| {
                    let r = ui.interact(slot, Id::unique("empty"), Sense::click_and_drag());
                    // Occupied cells don't call the empty-slot click handler.
                    ui.interact(other, Id::unique("occupied"), Sense::click());
                    fired |= double_click(&r, 1, &session.project, None).is_some();
                });
                fired
            };
            draw(vec![]);
            draw(vec![]);
            assert!(!draw(click(at)));
            assert!(!draw(interruption.clone()));
            assert!(!draw(click(at)), "interruption {interruption:?}");
            assert!(draw(click(at)));
            assert!(draw([click(at), click(at)].concat()));
        }
    }

    #[test]
    fn neighbouring_bars_do_not_share_a_double_click() {
        let session = Session::default();
        let screen = Screen::new(vec2(800., 500.));
        let axis = Axis {
            rect: Rect::from_min_size(pos2(40., 50.), vec2(400., 70.)),
            first: 0.,
            span: 7680.,
        };
        let draw = |events| {
            let mut fired = false;
            screen.frame(events, |ui| {
                let r = ui.interact(axis.rect, Id::unique("lane"), Sense::click_and_drag());
                fired |= double_click(&r, 1, &session.project, Some(axis)).is_some();
            });
            fired
        };
        draw(vec![]);
        draw(vec![]);
        let click = |x| {
            let at = axis.rect.center() + vec2(x, 0.);
            draw(press(at));
            draw(release(at))
        };
        assert!(!click(-1.));
        assert!(!click(1.));
        assert!(click(1.));
    }

    #[test]
    fn an_occupied_destination_never_leaves_an_unassigned_clip() {
        let initial = Transaction {
            at: At::Now,
            author: Author::Api,
            label: "Existing music".into(),
            cmds: serde_json::from_value(serde_json::json!([
                {"cmd":"add_track","name":"Keys"},
                {"cmd":"add_clip","track":0,"bars":1},
                {"cmd":"add_scene","name":"Intro"},
                {"cmd":"set_scene_clip","scene":2,"track":0,"clip":1},
                {"cmd":"place_clip","clip":1,"start":1440,"len":240}
            ]))
            .unwrap(),
        };
        let source = apply_tx(Session::default(), &initial, 0).unwrap().session;
        let (h, _ports, _thread) = conductor::spawn(source, Box::new(|_| true));
        let before = h.view();
        for dest in [Destination::Slot(SceneId(2)), Destination::Bar(0)] {
            let result = submit(
                &h,
                before.epoch(),
                &before.session.project,
                TrackId(0),
                dest,
            )
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
            assert!(result.is_err());
            let after = h.view();
            assert_eq!(after.session.project, before.session.project);
            assert_eq!(after.history_cursor, before.history_cursor);
        }
    }
}
