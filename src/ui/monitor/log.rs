//! The event log has its own vertical viewport so a new message can
//! follow the bottom of the list without scrolling Studio's controls.
use super::*;
use egui::{Align, Label, Layout, Response, Stroke, vec2};

struct Columns {
    time: f32,
    port: f32,
    channel: f32,
    route: f32,
}

impl Columns {
    fn new(width: f32) -> Self {
        Self {
            time: tokens::MONITOR_TIME.min(width * 0.18),
            port: tokens::MONITOR_PORT.min(width * 0.23),
            channel: tokens::MONITOR_CHANNEL.min(width * 0.12),
            route: (width * 0.25).min(tokens::MONITOR_SIDEBAR),
        }
    }

    fn header(&self, ui: &mut Ui) {
        for (width, label, name) in [
            (self.time, "Time (s)", "time"),
            (tokens::BUTTON_HEIGHT, "Direction", "direction"),
            (self.port, "Port / track", "port"),
            (self.channel, "Ch", "channel"),
            (ui.available_width(), "Message", "message"),
            (self.route, "Routing", "routing"),
        ] {
            let text = if name == "direction" { "I/O" } else { label };
            let width = if name == "message" {
                self.message_width(ui)
            } else {
                width
            };
            let response = column(
                ui,
                width.min(ui.available_width()),
                RichText::new(text).small().color(tokens::TEXT_MUTED),
            )
            .accessible_name(label);
            probe::identify(&response, &format!("monitor.events.{name}"));
        }
    }

    fn message_width(&self, ui: &Ui) -> f32 {
        (ui.available_width() - self.route - ui.spacing().item_spacing.x).max(0.)
    }

    fn event(&self, ui: &mut Ui, row: &rows::Row<'_>) {
        let r = row.last;
        let (time, way, raw) = event_row(r);
        let port = row.port_name;
        let message = row.message();
        let info = format!("{time} {way} {port} {raw}");
        let time_text = RichText::new(&time)
            .small()
            .monospace()
            .color(tokens::TEXT_MUTED);
        column(ui, self.time, time_text).on_hover_text(&time);
        let arrow = if r.dir == Dir::In {
            Icon::MidiIn
        } else {
            Icon::MidiOut
        };
        column(
            ui,
            tokens::BUTTON_HEIGHT,
            arrow.text().color(tokens::TEXT_MUTED),
        )
        .on_hover_text(way);
        column(ui, self.port, RichText::new(port)).on_hover_text(port);
        let ch = match r.msg {
            Observed::SysEx { .. } => None,
            Observed::Midi(msg) => msg.channel(),
        }
        .map_or_else(String::new, |ch| format!("{}", ch + 1));
        column(
            ui,
            self.channel,
            RichText::new(ch).monospace().color(tokens::TEXT_MUTED),
        );

        let mut text = RichText::new(&message);
        if matches!(r.msg, Observed::Midi(Msg::Clock | Msg::Control { .. })) {
            text = text.color(tokens::TEXT_MUTED);
        }
        let name = if row.count == 1 {
            info.clone()
        } else {
            format!("{time} {way} {port} {message}")
        };
        let response = column(ui, self.message_width(ui), text)
            .accessible_name(name)
            .on_hover_text(info);
        probe::identify(&response, &format!("monitor.event.{}", r.seq));
        let result = outcome::label(row.flow, r.msg);
        if !result.is_empty() {
            let response = column(
                ui,
                ui.available_width(),
                RichText::new(&result).small().color(tokens::TEXT_MUTED),
            )
            .accessible_name(&result)
            .on_hover_text(&result);
            probe::identify(&response, &format!("monitor.event.{}.route", r.seq));
        }
    }
}

fn column(ui: &mut Ui, width: f32, text: RichText) -> Response {
    ui.allocate_ui_with_layout(
        vec2(width.max(0.), tokens::MONITOR_ROW),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_width(width.max(0.));
            ui.add(Label::new(text).truncate())
        },
    )
    .inner
}

impl MonitorPanel {
    pub(super) fn log(&self, ui: &mut Ui) {
        // Group before filtering: hiding an intervening note must not turn
        // two separate knob movements into a single sweep.
        let mut rows = rows::group(
            self.shown
                .iter()
                .map(|entry| (&entry.record, entry.name.label.as_ref(), &entry.flow)),
        );
        rows.retain(|row| self.filters.keeps(row.last));
        egui::Frame::new()
            .fill(tokens::GROUND)
            .corner_radius(tokens::RADIUS_INNER)
            .inner_margin(tokens::SPACE_SM as i8)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.spacing_mut().item_spacing = vec2(tokens::SPACE_XS, 0.);
                let columns = Columns::new(ui.available_width());
                ui.horizontal(|ui| columns.header(ui));
                if rows.is_empty() {
                    let message = if self.shown.is_empty() {
                        "Waiting for MIDI"
                    } else {
                        "No matching events"
                    };
                    ui.centered_and_justified(|ui| ui.weak(message));
                    return;
                }
                ScrollArea::vertical()
                    .id_salt("midi_monitor_log")
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show_rows(ui, tokens::MONITOR_ROW, rows.len(), |ui, range| {
                        for i in range {
                            let line = ui.horizontal(|ui| columns.event(ui, &rows[i]));
                            let rect = line.response.rect;
                            ui.painter().hline(
                                rect.x_range(),
                                rect.bottom(),
                                Stroke::new(tokens::HAIRLINE, tokens::LINE),
                            );
                        }
                    });
            });
    }
}
