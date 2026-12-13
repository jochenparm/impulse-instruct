use super::*;
use egui::{Context, Direction, Event, Key, RawInput, accesskit::Toggled};

fn context() -> Context {
    let ctx = Context::default();
    font::install(&ctx);
    ctx.enable_accesskit();
    ctx
}

fn frame(ctx: &Context, input: RawInput, controls: impl FnMut(&mut Ui)) -> egui::FullOutput {
    let mut output = ctx.run_ui(input, controls);
    output.textures_delta.clear();
    output
}

#[test]
fn the_send_destination_is_painted_below_its_dial() {
    let output = frame(&context(), RawInput::default(), |ui| {
        parameter_knob(
            ui,
            "send",
            "Hall",
            &mut 0.5,
            tokens::TEXT,
            KnobFace {
                compact: true,
                ..Default::default()
            },
        );
    });
    let label = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Text(text) if text.galley.text() == "Hall" => Some(text.visual_bounding_rect()),
            _ => None,
        })
        .expect("destination name");
    let dial = output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            Shape::Circle(circle) if circle.fill == tokens::CONTROL => {
                Some(s.shape.visual_bounding_rect())
            }
            _ => None,
        })
        .expect("send dial");
    assert!(dial.bottom() <= label.top(), "{dial:?} above {label:?}");
    assert!((dial.center().x - label.center().x).abs() <= 1.0);
}

#[test]
fn midi_matrix_cells_distinguish_enabled_disabled_and_empty_without_font_symbols() {
    let mut size = None;
    for (enabled, action) in [
        (Some(true), "Remove enabled route"),
        (Some(false), "Remove disabled route"),
        (None, "Add route"),
    ] {
        let ctx = context();
        let mut center = egui::Pos2::ZERO;
        let output = frame(&ctx, RawInput::default(), |ui| {
            let cell = route_button(
                ui,
                "cell",
                "Keys",
                "Lead",
                RouteMark {
                    enabled,
                    ..Default::default()
                },
            );
            center = cell.rect.center();
            assert_eq!(cell.rect.size(), *size.get_or_insert(cell.rect.size()));
        });
        let update = output.platform_output.accesskit_update.unwrap();
        let (_, button) = update
            .nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some("cell"))
            .unwrap();
        assert_eq!(button.role(), Role::Button);
        assert_eq!(
            button.label().unwrap(),
            format!("{action} from Keys to Lead")
        );
        let mark = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Circle(circle) if circle.center == center => Some(circle),
                _ => None,
            })
            .expect("draw the state at the button centre");
        match enabled {
            Some(true) => {
                assert!(mark.radius > tokens::HAIRLINE);
                assert_eq!(mark.fill, tokens::TEXT);
            }
            Some(false) => {
                assert!(mark.radius > tokens::HAIRLINE && mark.stroke.width > 0.0);
                assert_eq!(mark.fill, Color32::TRANSPARENT);
            }
            None => assert_eq!(mark.radius, tokens::HAIRLINE),
        }
    }
}

#[test]
fn controls_expose_their_name_id_bounds_role_and_live_state() {
    let ctx = context();
    let mut gain = 0.5;
    let mut output = frame(&ctx, RawInput::default(), |ui| {
        button(ui, "add", "Add track");
        icon_button(ui, "play", "Play", Icon::Play, true);
        pill(ui, "scenes", "Scenes", false);
        toggle(ui, "loop", "Loop", &mut true);
        track_chip(ui, "bass", "Bass", tokens::TRACKS[0].1, true);
        for (id, state) in [
            ("empty", ClipState::Empty),
            ("stopped", ClipState::Stopped),
            ("playing", ClipState::Playing),
            ("queued", ClipState::Queued),
            ("locked", ClipState::Locked),
            ("preview", ClipState::Preview),
        ] {
            clip_cell(ui, id, "Phrase", tokens::TRACKS[0].1, state);
        }
        meter(ui, "left", "Left channel", Direction::LeftToRight, 0.25);
        meter(ui, "right", "Right channel", Direction::BottomUp, 0.75);
        fader(ui, "volume", "Volume", &mut gain);
        knob(ui, "cutoff", "Cutoff", &mut gain, tokens::TRACKS[0].1);
        agent_badge(ui, "producer", "Producer");
        avatar(ui, "player", "Drummer", tokens::AGENT);
        status_pill(ui, "status", "Writing", tokens::AGENT_TEXT);
        activity_light(ui, "active", true);
        activity_light(ui, "inactive", false);
        format_badge(ui, "format", "CLAP");
        section_label(ui, "section", "Format");
        ui.add_enabled_ui(false, |ui| button(ui, "off", "Unavailable"));
    });
    let update = output.platform_output.accesskit_update.take().unwrap();
    let node = |id: &str| {
        let mut matches = update
            .nodes
            .iter()
            .filter(|(_, n)| n.author_id() == Some(id));
        let (_, n) = matches.next().unwrap_or_else(|| panic!("missing {id}"));
        assert!(matches.next().is_none(), "duplicate {id}");
        let rect = n.bounds().expect("control bounds");
        assert!(
            rect.x0 < rect.x1 && rect.y0 < rect.y1,
            "{id} has no hit or display area"
        );
        n
    };
    for (id, name, role) in [
        ("add", "Add track", Role::Button),
        ("play", "Play", Role::Button),
        ("scenes", "Scenes", Role::Button),
        ("loop", "Loop", Role::Switch),
        ("bass", "Bass", Role::Button),
        ("left", "Left channel", Role::Meter),
        ("right", "Right channel", Role::Meter),
        ("volume", "Volume", Role::Slider),
        ("cutoff", "Cutoff", Role::Slider),
        ("producer", "Producer", Role::Label),
        ("player", "Drummer", Role::Label),
        ("status", "Writing", Role::Label),
        ("active", "Active", Role::Label),
        ("inactive", "Inactive", Role::Label),
        ("format", "CLAP", Role::Label),
        ("section", "Format", Role::Label),
        ("off", "Unavailable", Role::Button),
    ] {
        assert_eq!((node(id).label(), node(id).role()), (Some(name), role));
    }
    for (id, value) in [
        ("empty", "Empty"),
        ("stopped", "Stopped"),
        ("playing", "Playing"),
        ("queued", "Queued"),
        ("locked", "Locked"),
        ("preview", "Agent preview"),
    ] {
        assert_eq!(
            (node(id).label(), node(id).value()),
            (Some("Phrase"), Some(value))
        );
    }
    assert_eq!(node("bass").toggled(), Some(Toggled::True));
    let play = node("play").bounds().unwrap();
    assert_eq!(play.width(), play.height(), "round icon hit target");
    let avatar = node("player").bounds().unwrap();
    assert_eq!(avatar.width(), avatar.height());
    assert_eq!(node("play").toggled(), Some(Toggled::True));
    assert_eq!(node("scenes").toggled(), Some(Toggled::False));
    assert_eq!(node("loop").toggled(), Some(Toggled::True));
    assert!(node("off").is_disabled());
    for (id, value) in [
        ("left", 0.25),
        ("right", 0.75),
        ("cutoff", 0.5),
        ("volume", 0.5),
    ] {
        assert_eq!(node(id).numeric_value(), Some(value), "{id}");
        assert_eq!(node(id).min_numeric_value(), Some(0.0), "{id}");
        assert_eq!(node(id).max_numeric_value(), Some(1.0), "{id}");
    }
}

fn press_key(key: Key) -> RawInput {
    RawInput {
        events: vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }],
        ..Default::default()
    }
}

#[test]
fn focus_survives_relayout_and_keyboard_changes_the_control_by_id() {
    let ctx = context();
    let mut enabled = false;
    frame(&ctx, RawInput::default(), |ui| {
        toggle(ui, "loop", "Loop", &mut enabled).request_focus();
    });
    frame(&ctx, press_key(Key::Space), |ui| {
        button(ui, "new", "New sibling");
        let response = toggle(ui, "loop", "Repeat", &mut enabled);
        assert!(response.has_focus());
        assert!(response.changed());
    });
    assert!(enabled);
}

#[test]
fn knob_accepts_keyboard_adjustments_at_its_limits() {
    let ctx = context();
    let mut value = 0.995;
    let dial =
        |ui: &mut Ui, value: &mut f32| knob(ui, "cutoff", "Cutoff", value, tokens::TRACKS[0].1);
    frame(&ctx, RawInput::default(), |ui| {
        dial(ui, &mut value).request_focus()
    });
    frame(&ctx, RawInput::default(), |ui| {
        dial(ui, &mut value);
    });
    frame(&ctx, press_key(Key::ArrowUp), |ui| {
        assert!(dial(ui, &mut value).changed());
    });
    assert_eq!(value, 1.0);
    frame(&ctx, press_key(Key::End), |ui| {
        assert!(!dial(ui, &mut value).changed());
    });
    frame(&ctx, press_key(Key::Home), |ui| {
        assert!(dial(ui, &mut value).changed());
    });
    assert_eq!(value, 0.0);
}

#[test]
fn device_keyboard_gesture_has_one_owner_while_another_knob_is_hovered() {
    let ctx = context();
    let mut values = [0.25, 0.5];
    let mut second = egui::Pos2::ZERO;
    let mut draw = |input, focus, values: &mut [f32; 2]| {
        frame(&ctx, input, |ui| {
            ui.horizontal(|ui| {
                for (i, value) in values.iter_mut().enumerate() {
                    let name = ["first", "second"][i];
                    let r = parameter_knob(
                        ui,
                        name,
                        name,
                        value,
                        tokens::TRACKS[0].1,
                        KnobFace {
                            hover_keys: true,
                            ..Default::default()
                        },
                    );
                    if i == 0 && focus {
                        r.request_focus();
                    }
                    if i == 1 {
                        second = r.rect.center();
                    }
                }
            });
        });
        second
    };
    let hover = draw(RawInput::default(), true, &mut values);
    draw(
        RawInput {
            events: vec![
                Event::PointerMoved(hover),
                Event::Key {
                    key: Key::ArrowRight,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Default::default(),
                },
            ],
            ..Default::default()
        },
        false,
        &mut values,
    );
    assert!(values[0] > 0.25);
    assert_eq!(values[1], 0.5);
}
