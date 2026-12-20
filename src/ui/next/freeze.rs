//! Run the render away from the window. Keep the track that was painted until
//! its worker gets to commit, including during Undo and project changes.
use super::{kit, tokens as t};
use crate::{
    command::{At, Author, Command, Transaction},
    conductor::{Handle, View},
    library::Job,
    model::Track,
    projects::Handle as Projects,
    ui::probe,
};
use egui::{Context, Id, Rect, Response, Sense, Stroke, Ui, Vec2};
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Freeze,
    Unfreeze,
    Bounce,
}

#[derive(Clone)]
struct Request {
    action: Action,
    track: Arc<Track>,
    epoch: u64,
}

#[derive(Clone)]
struct Pressed(Weak<Track>);
impl PartialEq for Pressed {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

fn request_id() -> Id {
    Id::unique("render-track")
}

fn request(response: &Response, view: &View, track: &Arc<Track>, action: Action) {
    let epoch = view.epoch();
    if kit::clicked_on(response, (epoch, Pressed(Arc::downgrade(track)), action)) {
        response.ctx.data_mut(|d| {
            d.insert_temp(
                request_id(),
                Some(Request {
                    action,
                    track: track.clone(),
                    epoch,
                }),
            )
        });
    }
}

pub(super) fn menu(ui: &mut Ui, view: &View, track: &Arc<Track>, base: &str) {
    if track.is_group() {
        return;
    }
    let mut button = |action, label: &str, id: &str, help: &str| {
        let response = ui
            .add_enabled(!track.clips.is_empty(), egui::Button::new(label))
            .on_hover_text(help);
        probe::identify(&response, &format!("{base}.{id}"));
        request(&response, view, track, action);
        if response.clicked() {
            ui.close()
        }
    };
    if track.frozen.is_some() {
        button(
            Action::Unfreeze,
            "Unfreeze track",
            "unfreeze",
            "Restore the original clips and devices.",
        );
    } else {
        button(
            Action::Freeze,
            "Freeze track",
            "freeze",
            "Play a render of the track and release its devices until you unfreeze.",
        );
    }
    button(
        Action::Bounce,
        "Bounce in place",
        "bounce",
        "Replace the original clips and devices with rendered audio. Undo restores them.",
    );
}

pub(super) fn snowflake(ui: &Ui, rect: Rect, view: &View, track: &Arc<Track>, base: &str) {
    let id = format!("{base}.thaw");
    let response = ui.interact(rect, ui.make_persistent_id(&id), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Unfreeze track"));
    probe::identify(&response, &id);
    request(&response, view, track, Action::Unfreeze);
    let center = rect.center();
    let p = ui.painter_at(rect);
    if response.hovered() || response.has_focus() {
        p.circle_filled(center, t::SPACE_MD, t::CONTROL);
    }
    let stroke = Stroke::new(t::STROKE_WIDTH, t::TRACKS[8].1);
    for arm in 0..6 {
        let ray = Vec2::angled(std::f32::consts::TAU * arm as f32 / 6.);
        let tip = center + ray * t::SPACE_SM;
        p.line_segment([center, tip], stroke);
        for side in [-1., 1.] {
            p.line_segment(
                [
                    center + ray * t::SPACE_XS,
                    tip + ray.rot90() * side * t::SPACE_XS * 0.75,
                ],
                stroke,
            );
        }
    }
    response.on_hover_text("Unfreeze track · Restore the original clips and devices");
}

impl Request {
    fn run(self, handle: Handle, projects: Option<Projects>) -> Result<(), String> {
        let track = self.track.id;
        if self.action == Action::Unfreeze {
            let tx = Transaction {
                author: Author::User,
                at: At::Now,
                label: "Unfreeze track".into(),
                cmds: vec![Command::UnfreezeTrack { track }],
            };
            return handle
                .submit_checked(self.epoch, tx, "The frozen track changed", move |p| {
                    p.track(track).is_some_and(|t| Arc::ptr_eq(t, &self.track))
                })
                .recv()
                .map_err(|why| why.to_string())?
                .map(|_| ())
                .map_err(|why| why.to_string());
        }
        let projects = projects.ok_or("Project files are unavailable")?;
        projects
            .in_epoch(self.epoch)
            .render_track(&self.track, self.action == Action::Bounce, Author::User)
            .map(|_| ())
    }
}

#[derive(Default)]
pub(super) struct Render {
    job: Option<Job>,
    message: Option<String>,
}

impl Render {
    pub fn finish(&mut self, ctx: &Context, handle: &Handle, projects: Option<&Projects>) {
        if let Some(done) = self.job.as_ref().and_then(Job::outcome) {
            self.message = done.err();
            self.job = None;
        }
        let requested = ctx.data_mut(|d| d.remove_temp::<Option<Request>>(request_id()).flatten());
        if let Some(request) = requested
            && self.job.is_none()
        {
            let handle = handle.clone();
            let projects = projects.cloned();
            self.message = None;
            self.job = Some(Job::spawn("Render track", move || {
                request.run(handle, projects)
            }));
        }
        if let Some(why) = &self.message {
            let mut open = true;
            egui::Window::new("Track unchanged")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    probe::identify(&ui.label(why), "render.error");
                });
            if !open {
                self.message = None;
            }
        } else if self.job.is_some() {
            egui::Area::new(request_id().with("status"))
                .anchor(egui::Align2::CENTER_TOP, [0., t::TOP_HEIGHT])
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            probe::identify(&ui.label("Rendering track…"), "render.pending");
                        });
                    });
                });
        }
    }
}
