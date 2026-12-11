//! A live specimen of the controls used by the window, reachable from Studio.
use egui::{
    Align, CentralPanel, Color32, Direction, Frame, Layout, Margin, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Ui, vec2,
};

use super::{kit, kit::icon::Icon, style, tokens::*};

pub(super) struct Gallery {
    pub open: bool,
    playing: bool,
    locked: bool,
    preview: bool,
    gain: f32,
    cutoff: f32,
    track: usize,
}

impl Default for Gallery {
    fn default() -> Self {
        Self {
            open: false,
            playing: false,
            locked: false,
            preview: true,
            gain: 0.72,
            cutoff: 0.38,
            track: 0,
        }
    }
}

impl Gallery {
    pub fn show(&mut self, root: &mut Ui) {
        let board = Frame::new()
            .fill(GROUND)
            .inner_margin(Margin::symmetric(SPACE_XXXL as i8, SPACE_LG as i8));
        CentralPanel::default().frame(board).show(root, |ui| {
            ScrollArea::vertical()
                .id_salt("gallery.scroll")
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing = vec2(SPACE_LG, SPACE_XS);
                    ui.horizontal(|ui| {
                        let title_size = if ui.available_width() >= ASK_WIDTH {
                            DISPLAY
                        } else {
                            HEADING
                        };
                        ui.label(RichText::new("Soft machine").size(title_size).color(TEXT));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if kit::button(ui, "gallery.close", "Back to Studio").clicked() {
                                self.open = false;
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(SPACE_SM);
                    grid(ui, 4, 4, BROWSER_WIDTH, |ui, i| {
                        let (title, colours): (&str, &[(&str, Color32)]) = match i {
                            0 => (
                                "Surfaces",
                                &[
                                    ("Ground", GROUND),
                                    ("Panel", PANEL),
                                    ("Raised", RAISED),
                                    ("Control", CONTROL),
                                ],
                            ),
                            1 => (
                                "Text and line",
                                &[
                                    ("Text", TEXT),
                                    ("Muted", TEXT_MUTED),
                                    ("Line", LINE),
                                    ("Strong", LINE_STRONG),
                                ],
                            ),
                            2 => (
                                "Agent colour",
                                &[("Agents only", AGENT), ("Agent text", AGENT_TEXT)],
                            ),
                            _ => (
                                "Meters and heat",
                                &[
                                    ("Safe", METER_SAFE),
                                    ("Hot", METER_HOT),
                                    ("Clip", METER_CLIP),
                                    ("Stage heat", HEAT),
                                ],
                            ),
                        };
                        section(ui, title, |ui| {
                            ui.columns(colours.len(), |columns| {
                                for (col, &(name, colour)) in columns.iter_mut().zip(colours) {
                                    swatch(col, colour, SWATCH_HEIGHT, false);
                                    col.small(name);
                                    hex_label(col, colour);
                                }
                            });
                        });
                    });
                    ui.add_space(SPACE_SM);
                    section(ui, "Track colours", |ui| {
                        grid(ui, TRACKS.len(), TRACKS.len(), METER_LENGTH, |ui, index| {
                            let (name, colour) = TRACKS[index];
                            swatch(ui, colour, TRACK_SWATCH_HEIGHT, self.track == index);
                            let demo = DEMO_TRACKS.iter().position(|&i| i == index);
                            let names = ["Kick", "Hats", "Bass", "Chords", "Lead", "Voice"];
                            let caption = demo
                                .map_or_else(|| name.into(), |d| format!("{} · {name}", names[d]));
                            if kit::track_chip(
                                ui,
                                &format!("gallery.track.{index}"),
                                &caption,
                                colour,
                                self.track == index,
                            )
                            .clicked()
                            {
                                self.track = index;
                            }
                            hex_label(ui, colour);
                        });
                    });
                    ui.add_space(SPACE_SM);
                    grid(ui, 3, 3, BAND_WIDTH, |ui, i| match i {
                        0 => section(ui, "DM Sans", |ui| {
                            ui.spacing_mut().interact_size.y = CAPTION;
                            type_line(ui, DISPLAY, "Build", false);
                            type_line(ui, HEADING, "Writing the Drop", false);
                            type_line(ui, BODY, "Ask the band or type a command", false);
                            type_line(ui, CAPTION, "Played by Bassist, 3 devices", false);
                        }),
                        1 => section(ui, "DM Mono", |ui| {
                            ui.spacing_mut().interact_size.y = CAPTION;
                            type_line(ui, NUMERAL_DISPLAY, "5.3", true);
                            type_line(ui, HEADING, "124.0 BPM", true);
                            type_line(ui, BODY, "−3.2 dB   1.1 kHz", true);
                            type_line(ui, CAPTION, "48 kHz / 256   0 smp", true);
                        }),
                        _ => section(ui, "Spacing and radii", scales),
                    });
                    ui.add_space(SPACE_SM);
                    section(ui, "Components", |ui| {
                        // The clip examples take half the row on a desktop. Smaller windows
                        // put them below the controls so all the samples remain usable.
                        if ui.available_width() >= CLIP_WIDTH * 6.0 + SPACE_XXL {
                            ui.columns(2, |cols| {
                                self.controls(&mut cols[0]);
                                self.clips(&mut cols[1]);
                            });
                        } else {
                            self.controls(ui);
                            ui.add_space(SPACE_SM);
                            self.clips(ui);
                        }
                    });
                });
        });
    }

    fn controls(&mut self, ui: &mut Ui) {
        let colour = TRACKS[self.track].1;
        grid(ui, 3, 3, CLIP_WIDTH, |ui, index| match index {
            0 => {
                caption(ui, "Transport");
                ui.horizontal(|ui| {
                    if kit::icon_button(ui, "gallery.play", "Play", Icon::Play, self.playing)
                        .clicked()
                    {
                        self.playing = true;
                    }
                    if kit::icon_button(ui, "gallery.stop", "Stop", Icon::Stop, !self.playing)
                        .clicked()
                    {
                        self.playing = false;
                    }
                    if kit::icon_button(ui, "gallery.lock", "Lock", Icon::Lock, self.locked)
                        .clicked()
                    {
                        self.locked = !self.locked;
                    }
                });
                ui.add_enabled_ui(false, |ui| {
                    kit::button(ui, "gallery.disabled", "Disabled");
                });
            }
            1 => {
                caption(ui, "Toggle and badge");
                ui.horizontal(|ui| {
                    kit::toggle(ui, "gallery.preview", "Agent preview", &mut self.preview);
                    ui.label("Agent preview");
                });
                if self.preview {
                    kit::agent_badge(ui, "gallery.agent", "Producer");
                }
            }
            _ => {
                caption(ui, "Knob, fader and meter");
                ui.horizontal_top(|ui| {
                    kit::knob(ui, "gallery.cutoff", "Cutoff", &mut self.cutoff, colour);
                    kit::fader(ui, "gallery.gain", "Gain", &mut self.gain);
                    kit::meter(
                        ui,
                        "gallery.level",
                        "Level",
                        Direction::BottomUp,
                        if self.playing { self.gain } else { 0.0 },
                    );
                });
            }
        });
    }

    fn clips(&self, ui: &mut Ui) {
        caption(ui, "Clip cells");
        let colour = TRACKS[self.track].1;
        let examples = [
            (
                "gallery.clip.empty",
                "Empty slot",
                "Empty",
                kit::ClipState::Empty,
            ),
            (
                "gallery.clip.stopped",
                "Soft four",
                "Stopped",
                kit::ClipState::Stopped,
            ),
            (
                "gallery.clip.playing",
                "Drive four",
                "Playing",
                kit::ClipState::Playing,
            ),
            (
                "gallery.clip.queued",
                "Hook vox",
                "Queued",
                kit::ClipState::Queued,
            ),
            (
                "gallery.clip.locked",
                "Sus pads",
                "Locked",
                kit::ClipState::Locked,
            ),
            (
                "gallery.clip.preview",
                "Four + claps",
                "Agent preview",
                kit::ClipState::Preview,
            ),
        ];
        ui.scope(|ui| {
            ui.set_max_width(CLIP_WIDTH * 3.0 + ui.spacing().item_spacing.x * 2.0);
            grid(ui, examples.len(), 3, CLIP_WIDTH, |ui, i| {
                let (id, name, state, sample) = examples[i];
                kit::clip_cell(ui, id, name, colour, sample);
                caption(ui, state);
            });
        });
    }
}

/// Equally sized columns at desktop widths. Keep each sample's label and value
/// with its specimen when the user narrows the window.
fn grid(
    ui: &mut Ui,
    count: usize,
    max_columns: usize,
    min_width: f32,
    mut sample: impl FnMut(&mut Ui, usize),
) {
    let gap = ui.spacing().item_spacing.x;
    let columns = ((ui.available_width() + gap) / (min_width + gap)).floor() as usize;
    let columns = columns.clamp(1, max_columns);
    for start in (0..count).step_by(columns) {
        ui.columns(columns, |cols| {
            for (i, col) in cols.iter_mut().enumerate().take(count - start) {
                sample(col, start + i);
            }
        });
    }
}

fn section(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui)) {
    style::panel()
        .inner_margin(Margin::symmetric(SPACE_LG as i8, SPACE_MD as i8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(title).color(TEXT).strong().size(BODY));
            ui.add_space(SPACE_XS);
            body(ui);
        });
}

fn swatch(ui: &mut Ui, colour: Color32, height: f32, selected: bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let edge = if selected {
        Stroke::new(STROKE_WIDTH, TEXT)
    } else {
        Stroke::new(HAIRLINE, LINE_STRONG)
    };
    ui.painter()
        .rect(rect, RADIUS_SMALL, colour, edge, StrokeKind::Inside);
}

fn hex_label(ui: &mut Ui, colour: Color32) {
    let [r, g, b, _] = colour.to_array();
    ui.label(
        RichText::new(format!("#{r:02X}{g:02X}{b:02X}"))
            .monospace()
            .size(CAPTION)
            .color(TEXT),
    );
}

fn type_line(ui: &mut Ui, size: f32, sample: &str, numeric: bool) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{size:.0} pt"))
                .monospace()
                .size(CAPTION)
                .color(TEXT_MUTED),
        );
        let mut text = RichText::new(sample).size(size).color(TEXT);
        if numeric {
            text = text.family(kit::font::numeric_medium());
        } else if size >= HEADING {
            text = text.strong();
        }
        ui.label(text);
    });
}

fn caption(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(CAPTION).color(TEXT_MUTED));
}

fn scales(ui: &mut Ui) {
    ui.horizontal(|ui| {
        for s in [
            SPACE_XS, SPACE_SM, SPACE_MD, SPACE_LG, SPACE_XL, SPACE_XXL, SPACE_XXXL,
        ] {
            ui.vertical(|ui| {
                let (r, _) = ui.allocate_exact_size(egui::Vec2::splat(s), Sense::hover());
                ui.painter().rect_filled(r, RADIUS_MARKER, TEXT_MUTED);
                caption(ui, &format!("{s:.0}"));
            });
        }
    });
    ui.add_space(SPACE_SM);
    caption(ui, "Corners");
    ui.horizontal_wrapped(|ui| {
        for (radius, label) in [
            (RADIUS_SMALL, "8"),
            (RADIUS_MEDIUM, "12"),
            (RADIUS_LARGE, "20"),
            (RADIUS_PILL, "Pill"),
        ] {
            ui.vertical(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(SPACE_XXXL, SPACE_XL), Sense::hover());
                ui.painter().rect_filled(r, radius, CONTROL);
                caption(ui, label);
            });
        }
    });
    caption(ui, "Rows 34 pt  ·  Buttons 34 pt  ·  Clip cells 56 pt");
}
