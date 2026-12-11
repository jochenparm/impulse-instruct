//! The top bar: project card, transport and stat tiles, the ask line and the
//! engine readout; then undo, redo and history, the session's spend, the log
//! and the panel toggles.
use egui::{
    Align, Align2, Atom, FontId, Id, InnerResponse, Layout, Popup, Rect, RichText, Sense, Ui,
    UiBuilder, Vec2, WidgetInfo, pos2, text::LayoutJob, vec2,
};

use super::{Shell, ask, history, kit, kit::icon::Icon, state::View, tokens as t};
use crate::{conductor, console, projects, ui::probe};

/// Characters of the project's name the card shows.
const NAME_CHARS: usize = 18;

/// A part of the bar in its own rectangle, clipped to it.
fn part<R>(
    ui: &mut Ui,
    rect: Rect,
    layout: Layout,
    add: impl FnOnce(&mut Ui) -> R,
) -> InnerResponse<R> {
    ui.scope_builder(UiBuilder::new().max_rect(rect).layout(layout), |ui| {
        ui.set_clip_rect(rect.intersect(ui.clip_rect()));
        add(ui)
    })
}

/// The project card's second line. Busy says only that a save, an open or an
/// import is under way, not which.
fn saved(status: &projects::Status) -> &'static str {
    match (status.busy, status.dirty, status.name.is_some()) {
        (true, _, _) => "working",
        (false, true, _) => "unsaved changes",
        (false, false, true) => "saved",
        (false, false, false) => "not saved yet",
    }
}

/// "48 kHz / 256", "44.1 kHz / auto".
fn rate(sample_rate: u32, frames: Option<u32>) -> String {
    let khz = format!("{:.1}", f64::from(sample_rate) / 1000.0);
    let khz = khz.strip_suffix(".0").unwrap_or(&khz);
    let frames = frames.map_or_else(|| "auto".into(), |n| n.to_string());
    format!("{khz} kHz / {frames}")
}

/// Warnings and errors among the newest `new` of `lines`.
fn problems(lines: &[console::Line], new: u64) -> usize {
    let new = usize::try_from(new).unwrap_or(usize::MAX).min(lines.len());
    lines[lines.len() - new..]
        .iter()
        .filter(|l| l.level <= log::Level::Warn)
        .count()
}

fn project_card(status: &projects::Status) -> egui::Button<'static> {
    let logo = Atom::paint(Vec2::splat(t::LOGO_SIZE), |ui, atom| {
        let p = ui.painter();
        p.rect_filled(atom.rect, t::RADIUS_MEDIUM, t::TEXT);
        p.text(
            atom.rect.center(),
            Align2::CENTER_CENTER,
            Icon::Logo.text().text(),
            FontId::proportional(t::ICON_SIZE),
            t::GROUND,
        );
    });
    let mut job = LayoutJob::default();
    let name = history::shorten(status.name.as_deref().unwrap_or("Untitled"), NAME_CHARS);
    job.append(
        &name,
        0.0,
        egui::TextFormat::simple(FontId::proportional(t::BODY), t::TEXT),
    );
    job.append("\n", 0.0, egui::TextFormat::default());
    job.append(
        saved(status),
        0.0,
        egui::TextFormat::simple(FontId::proportional(t::CAPTION), t::TEXT_MUTED),
    );
    egui::Button::new((logo, job, Icon::Collapse.text().color(t::TEXT_MUTED))).frame(false)
}

impl Shell {
    pub(super) fn header(
        &mut self,
        ui: &mut Ui,
        view: &conductor::View,
        projects: Option<&projects::Handle>,
    ) {
        let full = ui.available_rect_before_wrap();
        let top = Rect::from_min_size(full.min, vec2(full.width(), t::TOP_ROW_HEIGHT));
        let second = Rect::from_min_max(pos2(full.left(), top.bottom()), full.max);
        let row = Layout::left_to_right(Align::Center);
        let back = Layout::right_to_left(Align::Center);

        // The tiles and the readout take the width they need; the ask line gets the room between.
        let left = part(ui, top, row, |ui| {
            let card = ui.scope(|ui| {
                projects.map(|p| {
                    let status = p.status();
                    self.projects.menu(ui, p, project_card(&status))
                })
            });
            let used = card.response.rect.width().min(t::PROJECT_CARD_WIDTH);
            ui.add_space(t::PROJECT_CARD_WIDTH - used);
            let activity = card.inner;
            ui.add_space(t::SPACE_LG);
            self.transport.show(ui, &self.workspace.handle, view);
            activity
        });
        let (activity, left) = (left.inner, left.response.rect);
        let right = Rect::from_min_max(pos2(left.right(), top.top()), top.max);
        let right = part(ui, right, back, |ui| {
            self.engine_readout(ui);
            if let Some(activity) = activity {
                activity.show(ui);
            }
        })
        .response
        .rect;
        let room = Rect::from_min_max(
            pos2(left.right() + t::SPACE_XL, top.top()),
            pos2(right.left() - t::SPACE_XL, top.bottom()),
        );
        let width = room.width().clamp(0.0, t::ASK_WIDTH);
        let ask = Align2::LEFT_CENTER.align_size_within_rect(vec2(width, t::ASK_HEIGHT), room);
        let action = part(ui, ask, row, |ui| {
            ui.add_enabled_ui(!self.projects.has_dialog(), |ui| {
                self.ask.show(ui, &self.workspace)
            })
            .inner
        })
        .inner;
        match action {
            Some(ask::Action::Show(next)) => self.window.view = next,
            Some(ask::Action::Undo) => drop(self.workspace.handle.undo()),
            Some(ask::Action::Redo) => drop(self.workspace.handle.redo()),
            Some(ask::Action::Save) => self.projects.save(),
            None => {}
        }

        let tools = part(ui, second, back, |ui| {
            let view = self.window.view;
            for (id, name, icon, open, available) in [
                (
                    "layout.panel.band",
                    "Band",
                    Icon::BandPanel,
                    &mut self.window.band,
                    view != View::Stage,
                ),
                (
                    "layout.panel.detail",
                    "Detail",
                    Icon::DetailPanel,
                    &mut self.window.detail,
                    view.supports_detail(),
                ),
                (
                    "layout.panel.browser",
                    "Browser",
                    Icon::BrowserPanel,
                    &mut self.window.browser,
                    view != View::Stage,
                ),
            ] {
                if ui
                    .add_enabled_ui(available, |ui| kit::icon_button(ui, id, name, icon, *open))
                    .inner
                    .clicked()
                {
                    *open = !*open;
                }
            }
            log_button(ui);
            ui.add_space(t::SPACE_SM);
            let spend = crate::ui::producer::spend_line(
                crate::llm::backend::session_spent_usd(),
                crate::config::get().budget_usd,
            );
            let spent = ui.label(
                RichText::new(format!("Spent this session {spend}"))
                    .size(t::CAPTION)
                    .color(t::TEXT_MUTED),
            );
            probe::identify(&spent, "spend.session");
            let model = self.workspace.agent.status(|s| s.model.clone());
            let model = if model.is_empty() {
                crate::config::model_short(&crate::config::get().roles.producer).to_string()
            } else {
                model
            };
            let shown = ui.label(RichText::new(model).size(t::CAPTION).color(t::TEXT));
            probe::identify(&shown.on_hover_text("The Producer's model"), "spend.model");
        })
        .response
        .rect;
        let chips = Rect::from_min_max(
            second.min,
            pos2(tools.left() - t::SPACE_MD, second.bottom()),
        );
        part(ui, chips, row, |ui| {
            history::show(ui, &self.workspace.handle, view)
        });
        ui.advance_cursor_after_rect(full);
    }

    /// Load as a bar and its share, late blocks, rate and frames; a click opens the audio setup.
    fn engine_readout(&mut self, ui: &mut Ui) {
        let engine = &self.workspace.engine;
        let line = engine.stats.as_ref().map(|s| s.line()).unwrap_or_default();
        let audio = engine
            .audio
            .info()
            .map_or_else(|| "Audio off".into(), |a| rate(a.sample_rate, a.frames));
        let caption = |text: &str| RichText::new(text).size(t::CAPTION).color(t::TEXT_MUTED);
        let value = |text: String| {
            RichText::new(text)
                .size(t::CAPTION)
                .monospace()
                .color(t::TEXT)
        };
        let group = ui.scope(|ui| {
            ui.label(caption(&audio));
            ui.label(value(line.late_blocks.to_string()));
            ui.label(caption("Late blocks"));
            ui.label(value(format!("{:.0} %", line.load * 100.0)));
            let (bar, _) =
                ui.allocate_exact_size(vec2(t::LOAD_BAR_WIDTH, t::LOAD_BAR_HEIGHT), Sense::hover());
            let p = ui.painter();
            p.rect_filled(bar, t::RADIUS_MARKER, t::CONTROL);
            let mut fill = bar;
            fill.set_width(bar.width() * line.load.clamp(0.0, 1.0));
            p.rect_filled(fill, t::RADIUS_MARKER, t::METER_SAFE);
            let x = bar.left() + bar.width() * line.peak.clamp(0.0, 1.0);
            p.line_segment(
                [pos2(x, bar.top()), pos2(x, bar.bottom())],
                egui::Stroke::new(t::STROKE_WIDTH, t::TEXT_MUTED),
            );
            ui.label(caption("Load"));
        });
        let open = ui.interact(
            group.response.rect,
            Id::unique("engine.status"),
            Sense::click(),
        );
        let name = format!(
            "{audio}, load {:.0} %, {} late blocks",
            line.load * 100.0,
            line.late_blocks
        );
        open.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, &name));
        probe::identify(&open, "engine.status");
        let api = self.api.as_deref().unwrap_or("API off");
        if open.on_hover_text(format!("Audio setup · {api}")).clicked() {
            self.workspace.studio.open_audio();
            self.window.view = View::Studio;
        }
    }
}

/// The console log behind a button that counts warnings and errors since it was last opened.
fn log_button(ui: &mut Ui) {
    let id = Id::unique("log.state");
    let pushed = console::pushed();
    // (lines seen when last opened, pushed count the cached count is for, that count)
    let (mut seen, cached_at, mut count) =
        ui.data_mut(|d| *d.get_temp_mut_or_default::<(u64, u64, usize)>(id));
    if cached_at != pushed {
        count = problems(&console::lines(), pushed.saturating_sub(seen));
    }
    let label = if count == 0 {
        String::new()
    } else {
        count.to_string()
    };
    let button = egui::Button::new((Icon::Log.text(), RichText::new(label).color(t::METER_HOT)))
        .fill(t::CONTROL)
        .corner_radius(t::RADIUS_PILL)
        .min_size(Vec2::splat(t::BUTTON_HEIGHT));
    let response = ui.add(button);
    probe::identify(&response, "log.open");
    let name = format!("Log, {count} warnings or errors");
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_label(name.as_str()));
    let response = response.on_hover_text(name);
    let shown = Popup::from_toggle_button_response(&response)
        .width(t::LOG_WIDTH)
        .show(|ui| {
            egui::ScrollArea::vertical()
                .max_height(t::LOG_HEIGHT)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in console::lines() {
                        let color = match line.level {
                            log::Level::Error => t::METER_CLIP,
                            log::Level::Warn => t::METER_HOT,
                            log::Level::Info => t::TEXT,
                            _ => t::TEXT_MUTED,
                        };
                        ui.label(
                            RichText::new(line.text)
                                .size(t::CAPTION)
                                .monospace()
                                .color(color),
                        );
                    }
                });
        });
    if shown.is_some() {
        seen = pushed;
        count = 0;
    }
    ui.data_mut(|d| d.insert_temp(id, (seen, pushed, count)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_says_whether_the_project_is_saved() {
        let status = |name: Option<&str>, dirty, busy| projects::Status {
            name: name.map(str::to_string),
            dirty,
            busy,
        };
        assert_eq!(saved(&status(Some("Night"), false, false)), "saved");
        assert_eq!(
            saved(&status(Some("Night"), true, false)),
            "unsaved changes"
        );
        assert_eq!(saved(&status(None, false, false)), "not saved yet");
        // Busy may be an open or an import as well as a save.
        assert_eq!(saved(&status(None, true, true)), "working");
        assert_eq!(saved(&status(Some("Night"), false, true)), "working");
    }

    #[test]
    fn the_rate_reads_in_kilohertz_and_frames() {
        assert_eq!(rate(48_000, Some(256)), "48 kHz / 256");
        assert_eq!(rate(44_100, None), "44.1 kHz / auto");
    }

    #[test]
    fn the_log_counts_warnings_and_errors_among_new_lines() {
        let line = |level| console::Line {
            level,
            text: String::new(),
        };
        let lines = [
            line(log::Level::Error),
            line(log::Level::Info),
            line(log::Level::Warn),
            line(log::Level::Debug),
        ];
        assert_eq!(problems(&lines, 0), 0);
        assert_eq!(problems(&lines, 2), 1);
        assert_eq!(problems(&lines, 4), 2);
        // More new lines than the console keeps: all of them are new.
        assert_eq!(problems(&lines, 99), 2);
    }
}
