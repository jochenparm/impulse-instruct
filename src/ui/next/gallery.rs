//! A live specimen of the controls used by the window, reachable from Studio.
use egui::{
    Align, CentralPanel, Color32, Frame, Layout, Margin, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, vec2,
};

use super::{kit, kit::icon::Icon, style, tokens::*};

pub(super) struct Gallery {
    pub open: bool,
    playing: bool,
    locked: bool,
    preview: bool,
    armed: bool,
    muted: bool,
    solo: bool,
    power: bool,
    editor: bool,
    drive: f32,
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
            armed: false,
            muted: false,
            solo: false,
            power: true,
            editor: false,
            drive: 0.38,
            gain: 0.35,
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
                        ui.label(
                            RichText::new("Soft machine")
                                .size(title_size)
                                .line_height(Some(title_size))
                                .color(TEXT_MUTED)
                                .variation(b"wght", WEIGHT_BOLD),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if kit::button(ui, "gallery.close", "Back to Studio").clicked() {
                                self.open = false;
                            }
                        });
                    });
                    ui.separator();
                    ui.add_space(SPACE_XS);
                    palette(ui);
                    ui.add_space(SPACE_XS);
                    section(ui, "Track colours", |ui| {
                        grid(ui, TRACKS.len(), TRACKS.len(), METER_LENGTH, |ui, index| {
                            let (name, colour) = TRACKS[index];
                            let demo = DEMO_TRACKS.iter().position(|&i| i == index);
                            let names = ["Kick", "Hats", "Bass", "Chords", "Lead", "Voice"];
                            let caption = demo
                                .map_or_else(|| name.into(), |d| format!("{} · {name}", names[d]));
                            let selected = self.track == index;
                            let swatch = egui::Button::new("")
                                .selected(selected)
                                .fill(colour)
                                .stroke(if selected {
                                    Stroke::new(STROKE_WIDTH, TEXT)
                                } else {
                                    Stroke::new(HAIRLINE, LINE_STRONG)
                                })
                                .corner_radius(RADIUS_SMALL);
                            let response = ui
                                .add_sized(vec2(ui.available_width(), TRACK_SWATCH_HEIGHT), swatch)
                                .accessible_name(&caption);
                            crate::ui::probe::identify(
                                &response,
                                &format!("gallery.track.{index}"),
                            );
                            if response.clicked() {
                                self.track = index;
                            }
                            ui.small(caption);
                            hex_label(ui, colour);
                        });
                    });
                    ui.add_space(SPACE_XS);
                    grid(ui, 3, 3, BAND_WIDTH, |ui, i| {
                        let title = ["DM Sans", "DM Mono", "Spacing and radii"][i];
                        section(ui, title, |ui| {
                            // Align the cards to the tallest specimen, the numeric display.
                            ui.set_min_height(
                                NUMERAL_DISPLAY + HEADING + BODY + CAPTION + SPACE_XL,
                            );
                            ui.spacing_mut().interact_size.y = CAPTION;
                            match i {
                                0 => {
                                    type_line(ui, DISPLAY, "Build", false);
                                    type_line(ui, HEADING, "Writing the Drop", false);
                                    type_line(ui, BODY, "Ask the band or type a command", false);
                                    type_line(ui, CAPTION, "Played by Bassist, 3 devices", false);
                                }
                                1 => {
                                    type_line(ui, NUMERAL_DISPLAY, "5.3", true);
                                    type_line(ui, HEADING, "124.0 BPM", true);
                                    type_line(ui, BODY, "−3.2 dB   1.1 kHz", true);
                                    type_line(ui, CAPTION, "48 kHz / 256   0 smp", true);
                                }
                                _ => scales(ui),
                            }
                        });
                    });
                    ui.add_space(SPACE_XS);
                    section(ui, "Components", |ui| {
                        self.components(ui);
                    });
                });
        });
    }

    fn components(&mut self, ui: &mut Ui) {
        let available = ui.available_width();
        let gap = SPACE_XL;
        let widths = [
            (BUTTON_HEIGHT + SPACE_SM) * 8.0,
            CLIP_WIDTH + SPACE_XL,
            METER_LENGTH,
            METER_LENGTH,
            BROWSER_WIDTH,
            CLIP_WIDTH * 3.0 + SPACE_SM * 2.0,
        ];
        ui.spacing_mut().item_spacing.x = ((available - widths.iter().sum::<f32>())
            / (widths.len() - 1) as f32)
            .clamp(gap, SPACE_XXXL);
        ui.with_layout(
            Layout::left_to_right(Align::Min).with_main_wrap(true),
            |ui| {
                for (i, width) in widths.into_iter().enumerate() {
                    let width = width.min(available);
                    let height = METER_LENGTH + BUTTON_HEIGHT + SPACE_XL;
                    ui.allocate_ui_with_layout(
                        vec2(width, height),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_min_width(width);
                            ui.spacing_mut().item_spacing.x = SPACE_SM;
                            match i {
                                0 => self.buttons(ui),
                                1 => self.chips(ui),
                                2 => self.knobs(ui),
                                3 => self.fader(ui),
                                4 => self.cards(ui),
                                _ => self.clips(ui),
                            }
                        },
                    );
                }
            },
        );
    }

    fn chips(&mut self, ui: &mut Ui) {
        kit::section_label(ui, "gallery.caption.chips", "Toggle and chips");
        kit::toggle(ui, "gallery.preview", "Agent preview", &mut self.preview);
        if self.preview {
            kit::agent_badge(ui, "gallery.agent", "Producer");
        }
        let bass = DEMO_TRACKS[2];
        if kit::track_chip(
            ui,
            "gallery.chip.bass",
            "Bass",
            TRACKS[bass].1,
            self.track == bass,
        )
        .clicked()
        {
            self.track = bass;
        }
    }

    fn knobs(&mut self, ui: &mut Ui) {
        kit::section_label(ui, "gallery.caption.knobs", "Knobs");
        ui.add_enabled_ui(self.power, |ui| {
            ui.horizontal_top(|ui| {
                let colour = TRACKS[self.track].1;
                let cutoff = format!("{:.1} kHz", self.cutoff * 3.0);
                kit::parameter_knob(
                    ui,
                    "gallery.cutoff",
                    "Cutoff",
                    &mut self.cutoff,
                    colour,
                    kit::KnobFace {
                        readout: Some(&cutoff),
                        agent_ring: self.preview,
                        ..Default::default()
                    },
                );
                kit::parameter_knob(
                    ui,
                    "gallery.drive",
                    "Drive",
                    &mut self.drive,
                    colour,
                    kit::KnobFace {
                        modulation: Some((0.2, 0.5)),
                        ..Default::default()
                    },
                );
            });
        });
    }

    fn fader(&mut self, ui: &mut Ui) {
        kit::section_label(ui, "gallery.caption.level", "Fader and meter");
        let amp = if self.playing && !self.muted {
            self.gain * 2.0
        } else {
            0.0
        };
        kit::channel_level(
            ui,
            "gallery",
            "Channel",
            &mut self.gain,
            TRACKS[self.track].1,
            Some(([amp, amp * 0.8], [amp * 1.2, amp])),
        );
    }

    fn buttons(&mut self, ui: &mut Ui) {
        kit::section_label(ui, "gallery.caption.buttons", "Icon buttons");
        ui.horizontal_wrapped(|ui| {
            if kit::icon_button(ui, "gallery.play", "Play", Icon::Play, self.playing).clicked() {
                self.playing = true;
            }
            if kit::icon_button(ui, "gallery.stop", "Stop", Icon::Stop, !self.playing).clicked() {
                self.playing = false;
            }
            for (id, name, icon, state) in [
                ("gallery.arm", "Record arm", Icon::Arm, &mut self.armed),
                ("gallery.lock", "Lock", Icon::Lock, &mut self.locked),
                ("gallery.mute", "Mute", Icon::Mute, &mut self.muted),
                ("gallery.solo", "Solo", Icon::Solo, &mut self.solo),
                ("gallery.power", "Power", Icon::Power, &mut self.power),
            ] {
                if kit::icon_button(ui, id, name, icon, *state).clicked() {
                    *state = !*state;
                }
            }
            let editor = kit::icon_button(
                ui,
                "gallery.editor",
                "Open editor",
                Icon::OpenEditor,
                self.editor,
            );
            if editor.clicked() {
                self.editor = !self.editor;
            }
            egui::Popup::from_response(&editor)
                .open_bool(&mut self.editor)
                .show(|ui| {
                    ui.strong("Sub Mono");
                    kit::knob(
                        ui,
                        "gallery.editor.cutoff",
                        "Cutoff",
                        &mut self.cutoff,
                        TRACKS[self.track].1,
                    );
                });
        });
        ui.add_enabled_ui(false, |ui| {
            kit::button(ui, "gallery.disabled", "Disabled");
        });
    }

    fn cards(&self, ui: &mut Ui) {
        kit::section_label(ui, "gallery.caption.card", "Card");
        let colour = if self.preview { AGENT } else { LINE_STRONG };
        style::inner_card()
            .stroke(Stroke::new(STROKE_WIDTH, colour))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    kit::avatar(ui, "gallery.avatar", "Drummer", colour);
                    ui.vertical(|ui| {
                        ui.strong("Drummer");
                        caption(ui, "Kick, Hats");
                    });
                });
                ui.horizontal(|ui| {
                    let (status, ink) = if self.preview {
                        ("Writing", AGENT_TEXT)
                    } else {
                        ("Idle", TEXT_MUTED)
                    };
                    kit::status_pill(ui, "gallery.status", status, ink);
                    if self.preview {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            caption(ui, "in 3 bars");
                        });
                    }
                });
            });
        kit::section_label(ui, "gallery.caption.row", "List row");
        style::inner_card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label("Sub Mono");
                    caption(ui, "on Bass");
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    kit::format_badge(ui, "gallery.format", "LV2");
                });
            });
        });
    }

    fn clips(&self, ui: &mut Ui) {
        kit::section_label(ui, "gallery.caption.clips", "Clip cells");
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

fn palette(ui: &mut Ui) {
    let groups: [(&str, &[(&str, Color32)]); 4] = [
        (
            "Surfaces",
            &[
                ("Ground", GROUND),
                ("Panel", PANEL),
                ("Raised", RAISED),
                ("Control", CONTROL),
            ],
        ),
        (
            "Text and line",
            &[("Text", TEXT), ("Muted", TEXT_MUTED), ("Line", LINE)],
        ),
        (
            "Agent colour",
            &[("Agents only", AGENT), ("Agent text", AGENT_TEXT)],
        ),
        (
            "Meters and heat",
            &[
                ("Safe", METER_SAFE),
                ("Hot", METER_HOT),
                ("Clip", METER_CLIP),
            ],
        ),
    ];
    let sample = |ui: &mut Ui, index: usize| {
        let (title, colours) = groups[index];
        section(ui, title, |ui| {
            let caption_height = ui.text_style_height(&egui::TextStyle::Small);
            ui.set_min_height(
                2.0 * SWATCH_HEIGHT + 4.0 * caption_height + 3.0 * ui.spacing().item_spacing.y,
            );
            let swatches = |ui: &mut Ui, colours: &[(&str, Color32)]| {
                ui.columns(colours.len(), |columns| {
                    for (col, &(name, colour)) in columns.iter_mut().zip(colours) {
                        swatch(col, colour);
                        caption(col, name);
                        hex_label(col, colour);
                    }
                });
            };
            swatches(ui, colours);
            if index == 3 {
                swatches(ui, &[("Stage heat", HEAT)]);
            }
        });
    };
    if ui.available_width() < BROWSER_WIDTH * 4.0 {
        grid(ui, groups.len(), 2, BROWSER_WIDTH, sample);
        return;
    }
    let gap = ui.spacing().item_spacing.x;
    let unit = (ui.available_width() - gap * 3.0) / 12.0;
    ui.horizontal_top(|ui| {
        for (i, share) in [4.0, 3.0, 3.0, 2.0].into_iter().enumerate() {
            ui.allocate_ui_with_layout(
                egui::Vec2::X * (unit * share),
                Layout::top_down(Align::Min),
                |ui| sample(ui, i),
            );
        }
    });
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

fn swatch(ui: &mut Ui, colour: Color32) {
    let (rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), SWATCH_HEIGHT), Sense::hover());
    ui.painter().rect(
        rect,
        RADIUS_SMALL,
        colour,
        Stroke::new(HAIRLINE, LINE_STRONG),
        StrokeKind::Inside,
    );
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
        let mut text = RichText::new(sample)
            .size(size)
            .line_height(Some(size * 1.05))
            .color(TEXT);
        if numeric {
            text = text.family(kit::font::numeric_medium());
        } else if size >= HEADING {
            text = text.variation(
                b"wght",
                if size == DISPLAY {
                    WEIGHT_BOLD
                } else {
                    WEIGHT_SEMIBOLD
                },
            );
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
