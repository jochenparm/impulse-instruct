//! Creation commands shared by the menu bar, the empty grid and the keyboard.
use super::{Creation, State, Workspace, create, kit, named, song, state_id};
use crate::{
    command::Command,
    conductor::View,
    model::{Project, SceneId, TrackId},
    ui::next::{
        Selection,
        kit::shortcuts::{self, Action, Create},
        selection::{Cursor, EditSelection},
        state::View as Page,
    },
};
use egui::{Context, Ui};

fn empty_slot(project: &Project, selection: &EditSelection) -> Option<(TrackId, SceneId)> {
    let Cursor::Scene(track, scene) = selection.cursor? else {
        return None;
    };
    (selection.focus == Selection::Track(track)
        && project.track(track)?.is_midi()
        && !project.scene(scene)?.clips.contains_key(&track))
    .then_some((track, scene))
}

impl Workspace {
    pub(in crate::ui::next) fn can_create(&self, item: Create, page: Page, view: &View) -> bool {
        match item {
            Create::Clip => {
                page == Page::Scenes
                    && empty_slot(view.project_at(self.handle.clock().1), &self.selection).is_some()
            }
            Create::Locator => page == Page::Timeline,
            _ => true,
        }
    }

    pub(in crate::ui::next) fn create(&mut self, ctx: &Context, view: &View, item: Create) {
        let project = view.project_at(self.handle.clock().1);
        match item {
            Create::Track => self.handle.user(
                "Add track",
                Command::AddTrack {
                    name: format!("Track {}", project.tracks.len() + 1),
                    role: None,
                },
            ),
            Create::AudioTrack => self.handle.user(
                "Add audio track",
                Command::AddAudioTrack {
                    name: format!("Audio {}", project.tracks.len() + 1),
                    role: None,
                },
            ),
            Create::Return => self.handle.user(
                "Add return track",
                Command::AddBus {
                    name: format!("Return {}", project.buses.len() + 1),
                },
            ),
            Create::Scene => self.handle.user("Add scene", create::new_scene(project)),
            Create::Locator => self.timeline.add_at_cursor(&self.handle, project),
            Create::Clip => {
                let Some((track, scene)) = empty_slot(project, &self.selection) else {
                    return;
                };
                let clip = Creation::submit(
                    &self.handle,
                    view,
                    project,
                    track,
                    create::Destination::Slot(scene),
                    None,
                );
                // Both menus run outside the grid's own paint pass.
                ctx.data_mut(|d| {
                    let state = d.get_temp_mut_or_default::<State>(state_id());
                    state.pending = Some((self.selection.clone(), clip));
                    state.error = None;
                });
            }
        }
    }

    pub(in crate::ui::next) fn create_menu(
        &mut self,
        ui: &mut Ui,
        page: Page,
        view: &View,
        scope: &str,
    ) {
        let (playing, tick) = self.handle.clock();
        let project = view.project_at(tick);
        for entry in shortcuts::entries() {
            let Action::Create(item) = entry.action else {
                continue;
            };
            if item == Create::Locator && page != Page::Timeline {
                continue;
            }
            let enabled = self.can_create(item, page, view);
            let button = entry.button(ui, enabled, scope);
            let target = (view.epoch(), project.rev, item, self.selection.cursor);
            if kit::clicked_on(&button, target) {
                ui.close();
                self.create(ui.ctx(), view, item);
                return;
            }
        }
        ui.separator();
        self.band.player_menu(ui, &self.handle, view);
        let chain = ui.menu_button("Scene to the song chain", |ui| {
            song::menu(ui, project, view, playing, tick as u64, &self.handle);
        });
        named(chain.response, "song.chain");
    }
}
