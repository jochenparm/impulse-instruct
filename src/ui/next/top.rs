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

/// Widths of the top row's parts as last drawn. A part that gives way keeps
/// its last width, so it comes back once that fits again.
#[derive(Clone, Copy, Debug, Default)]
struct Parts {
    /// The project card's mark and the transport up to the Time tile.
    left: f32,
    /// What the card's fixed width adds to the card.
    spare: f32,
    /// The Playing at, Swing and Position tiles.
    tiles: f32,
    /// What the project's name and state add to the card.
    name: f32,
    /// The engine readout without its words, with the project's activity.
    readout: f32,
    /// What the readout's words add to it.
    words: f32,
}

/// What the top row shows.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Split {
    words: bool,
    readout: bool,
    spare: bool,
    tiles: bool,
    name: bool,
    /// The widest the left side may draw; past it the side is cut off.
    left: f32,
    ask: f32,
}

/// Fit the top row's parts into `row`. Until the ask line has its minimum,
/// the readout's words give way, then the whole readout, the card's spare
/// width, the Playing at, Swing and Position tiles, then the card's name and
/// state (its mark still opens the menu), so the tempo and the meter stay
/// whole down to the least window; the left side never takes the ask line's
/// minimum. The ask line takes the rest, up to its own width. A gap follows
/// the left side, and another comes before the readout.
fn split(row: f32, parts: Parts) -> Split {
    let room = row - t::SPACE_XL;
    let sides = |s: &Split| {
        let shown = |on: bool, width: f32| if on { width } else { 0.0 };
        let readout = t::SPACE_XL + parts.readout + shown(s.words, parts.words);
        (
            parts.left
                + shown(s.spare, parts.spare)
                + shown(s.tiles, parts.tiles)
                + shown(s.name, parts.name),
            shown(s.readout, readout),
        )
    };
    let mut split = Split {
        words: true,
        readout: true,
        spare: true,
        tiles: true,
        name: true,
        left: room,
        ask: 0.0,
    };
    let give_way: [fn(&mut Split); 5] = [
        |s| s.words = false,
        |s| s.readout = false,
        |s| s.spare = false,
        |s| s.tiles = false,
        |s| s.name = false,
    ];
    for give in give_way {
        let (left, right) = sides(&split);
        if left + right + t::ASK_MIN_WIDTH <= room {
            break;
        }
        give(&mut split);
    }
    let (left, right) = sides(&split);
    split.left = (room - right - t::ASK_MIN_WIDTH).max(0.0);
    split.ask = (room - left.min(split.left) - right).clamp(0.0, t::ASK_WIDTH);
    split
}

/// The project card's second line.
fn folder_status(status: &projects::Status) -> &'static str {
    if status.error.is_some() {
        "storage error"
    } else if status.busy {
        "project busy"
    } else if status.warning.is_some() {
        "project notice"
    } else if !status.history_enabled {
        "history off"
    } else {
        "always saved"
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

/// The project card; with `words`, also its name and whether it is saved.
/// Then the width the words take in the card, shown or not.
fn project_card(ui: &Ui, status: &projects::Status, words: bool) -> (egui::Button<'static>, f32) {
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
    let name = history::shorten(&status.name, NAME_CHARS);
    job.append(
        &name,
        0.0,
        egui::TextFormat::simple(FontId::proportional(t::BODY), t::TEXT),
    );
    job.append("\n", 0.0, egui::TextFormat::default());
    job.append(
        folder_status(status),
        0.0,
        egui::TextFormat::simple(FontId::proportional(t::CAPTION), t::TEXT_MUTED),
    );
    // The card's atoms stand apart by the icon spacing.
    let width = ui.painter().layout_job(job.clone()).size().x + ui.spacing().icon_spacing;
    let chevron = Icon::Collapse.text().color(t::TEXT_MUTED);
    let card = if words {
        egui::Button::new((logo, job, chevron))
    } else {
        egui::Button::new((logo, chevron))
    };
    (card.frame(false), width)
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

        // The tiles and the readout give way, as last frame's widths say, so
        // the ask line between them keeps its minimum.
        let parts_id = Id::unique("top.parts");
        let mut parts: Parts = ui.data(|d| d.get_temp(parts_id)).unwrap_or_default();
        let split = split(top.width(), parts);
        let bound = Rect::from_min_size(top.min, vec2(split.left, top.height()));
        let left = part(ui, bound, row, |ui| {
            let card = ui.scope(|ui| {
                projects.map(|p| {
                    let status = p.status();
                    let (card, words) = project_card(ui, &status, split.name);
                    let menu = self.projects.menu(ui, p, card);
                    if !split.name {
                        // The mark alone still names the project.
                        let name = format!("{}, {}", status.name, folder_status(&status));
                        let card = menu.response;
                        card.ctx
                            .accesskit_node_builder(card.id, |n| n.set_label(name.as_str()));
                        card.on_hover_text(name);
                    }
                    (menu.inner, words)
                })
            });
            let spare = (t::PROJECT_CARD_WIDTH - card.response.rect.width()).max(0.0);
            if split.spare {
                ui.add_space(spare);
            }
            ui.add_space(t::SPACE_LG);
            let tiles = self
                .transport
                .show(ui, &self.workspace.handle, view, split.tiles);
            (card.inner, spare, tiles)
        });
        let ((card, spare, tiles), drawn) = (left.inner, left.response.rect);
        let (activity, words) = card.unzip();
        // Without its words the card would leave more to spare than with them.
        if split.name {
            parts.spare = spare;
        }
        parts.name = words.unwrap_or_default();
        parts.tiles = tiles.unwrap_or(parts.tiles);
        parts.left = drawn.width() - tiles.unwrap_or_default();
        if split.spare {
            parts.left -= spare;
        }
        if split.name {
            parts.left -= parts.name;
        }
        let left = drawn.right().min(bound.right());
        let right = Rect::from_min_max(pos2(left, top.top()), top.max);
        let right = part(ui, right, back, |ui| {
            if !split.readout {
                return None;
            }
            let words = self.engine_readout(ui, split.words);
            if let Some(activity) = activity {
                activity.show(ui);
            }
            Some(words)
        });
        let end = match right.inner {
            Some(words) => {
                parts.words = words.unwrap_or(parts.words);
                parts.readout = right.response.rect.width() - words.unwrap_or_default();
                right.response.rect.left() - t::SPACE_XL
            }
            None => top.right(),
        };
        ui.data_mut(|d| d.insert_temp(parts_id, parts));
        let room = Rect::from_min_max(pos2(left + t::SPACE_XL, top.top()), pos2(end, top.bottom()));
        let width = room.width().min(split.ask).max(0.0);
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
            Some(ask::Action::Checkpoint) => {
                if let Some(projects) = projects {
                    self.projects.checkpoint(ui.ctx(), projects);
                }
            }
            None => {}
        }

        let tools = part(ui, second, back, |ui| {
            let detail_available = self.detail_target(view).is_some();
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
                    view.supports_detail() && detail_available,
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
            if self.window.detail {
                self.window.mixer = false;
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
            // Until a turn has run on a model, the configured one stands in,
            // and the control's value tells which it is.
            let model = self.workspace.agent.status(|s| s.model.clone());
            let (model, source) = if model.is_empty() {
                let configured = &crate::config::get().roles.producer;
                (
                    crate::config::model_short(configured).to_string(),
                    "configured",
                )
            } else {
                (model, "reported")
            };
            let shown = ui.label(RichText::new(&model).size(t::CAPTION).color(t::TEXT));
            shown.ctx.accesskit_node_builder(shown.id, |node| {
                node.set_label(model.as_str());
                node.set_value(source);
            });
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

    /// Load as a bar and its share, late blocks, rate and frames; a click
    /// opens the audio setup. With `words`, also the rate and the captions;
    /// then their width.
    fn engine_readout(&mut self, ui: &mut Ui, words: bool) -> Option<f32> {
        let engine = &self.workspace.engine;
        let line = engine.stats.as_ref().map(|s| s.line()).unwrap_or_default();
        let audio = engine
            .audio
            .info()
            .map_or_else(|| "Audio off".into(), |a| rate(a.sample_rate, a.frames));
        let caption = |ui: &mut Ui, text: &str| {
            if !words {
                return 0.0;
            }
            let text = RichText::new(text).size(t::CAPTION).color(t::TEXT_MUTED);
            ui.label(text).rect.width() + ui.spacing().item_spacing.x
        };
        let value = |text: String| {
            RichText::new(text)
                .size(t::CAPTION)
                .monospace()
                .color(t::TEXT)
        };
        let mut said = 0.0;
        let group = ui.scope(|ui| {
            said += caption(ui, &audio);
            ui.label(value(line.late_blocks.to_string()));
            said += caption(ui, "Late blocks");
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
            said += caption(ui, "Load");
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
        words.then_some(said)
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
    fn the_card_reports_the_project_folder_status() {
        let mut status = projects::Status {
            name: "Night".into(),
            busy: false,
            history_enabled: true,
            history_off_reason: None,
            checkpoints: Vec::new(),
            error: None,
            warning: None,
        };
        assert_eq!(folder_status(&status), "always saved");
        status.history_enabled = false;
        assert_eq!(folder_status(&status), "history off");
        status.warning = Some("Using the last known plugin sound".into());
        assert_eq!(folder_status(&status), "project notice");
        status.busy = true;
        assert_eq!(folder_status(&status), "project busy");
        status.error = Some("disk full".into());
        assert_eq!(folder_status(&status), "storage error");
    }

    /// Widths the top row measures with the reference tracks.
    const PARTS: Parts = Parts {
        left: 389.0,
        spare: 47.0,
        tiles: 158.0,
        readout: 108.0,
        words: 185.0,
        name: 101.0,
    };

    /// The same while the song plays at another tempo, so the Playing at
    /// tile shows, with the longest name the card shows.
    const PLAYING: Parts = Parts {
        tiles: 158.0 + 150.0,
        spare: 0.0,
        name: 150.0,
        ..PARTS
    };

    /// The top row of a window `window` points wide: less the panel's frame.
    fn row(window: f32) -> f32 {
        window - 2.0 * (f32::from(t::PANEL_MARGIN) + t::HAIRLINE + t::SPACE_LG)
    }

    #[test]
    fn the_top_row_gives_way_so_the_ask_line_keeps_its_minimum() {
        let wide = split(row(1920.0), PARTS);
        assert!(
            wide.words && wide.readout && wide.spare && wide.tiles && wide.name,
            "{wide:?}"
        );
        assert_eq!(wide.ask, t::ASK_WIDTH);
        assert!(
            wide.left >= PARTS.left + PARTS.spare + PARTS.tiles + PARTS.name,
            "{wide:?}"
        );

        let laptop = split(row(1280.0), PARTS);
        assert!(!laptop.words && laptop.readout && laptop.spare && laptop.tiles && laptop.name);
        assert!(laptop.ask >= t::ASK_MIN_WIDTH, "{laptop:?}");

        // At the least window everything gives way, the card's name last, so
        // the card's mark, the transport, the tempo and the meter stay whole.
        let least = split(row(800.0), PARTS);
        assert!(
            !least.readout && !least.spare && !least.tiles && !least.name,
            "{least:?}"
        );
        assert!(least.left >= PARTS.left, "{least:?}");
        assert!(least.ask >= t::ASK_MIN_WIDTH, "{least:?}");

        // Below it the left side is cut off rather than the ask line.
        let below = split(row(600.0), PARTS);
        assert!(below.left < PARTS.left, "{below:?}");
        assert_eq!(below.ask, t::ASK_MIN_WIDTH);
    }

    /// What the left side draws with `s`.
    fn left_of(s: &Split, parts: Parts) -> f32 {
        let shown = |on: bool, width: f32| if on { width } else { 0.0 };
        parts.left
            + shown(s.spare, parts.spare)
            + shown(s.tiles, parts.tiles)
            + shown(s.name, parts.name)
    }

    #[test]
    fn parts_give_way_in_order_at_every_width() {
        for parts in [PARTS, PLAYING] {
            for window in (800..=1920).step_by(10) {
                let s = split(row(window as f32), parts);
                let shown = [s.words, s.readout, s.spare, s.tiles, s.name];
                // Once a part shows, every part after it in the order does too.
                let first = shown.iter().position(|&on| on).unwrap_or(shown.len());
                assert!(shown[first..].iter().all(|&on| on), "{window}: {s:?}");
                assert!(s.ask >= t::ASK_MIN_WIDTH, "{window}: {s:?}");
                // From the least window up, no tile is cut: the meter pair stays whole.
                assert!(left_of(&s, parts) <= s.left, "{window}: cut at {s:?}");
            }
        }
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
