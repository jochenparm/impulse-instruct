//! One egui frame at a time, with what each named control showed (tests only).

use std::collections::BTreeMap;

use egui::{Context, Event, PointerButton, Pos2, RawInput, Rect, Ui, Vec2, pos2};

pub(super) fn test_window(
    source: crate::command::Session,
    ctx: Context,
    name: &str,
) -> super::Shell {
    use crate::{agent, api::EngineApi, conductor, ui::next::Shell};

    let (handle, _clock, _) = conductor::spawn(source, Box::new(|_| true));
    let engine = EngineApi {
        data_dir: std::env::temp_dir().join(format!("km-window-{name}-{}", std::process::id())),
        ..Default::default()
    };
    let agent = agent::spawn_with(
        handle.clone(),
        engine.registry.clone(),
        agent::scripted_models(vec![], vec![]),
        agent::outside::Outside::new(None, engine.data_dir.clone()).without_provider(),
    );
    Shell::new(ctx, None, handle, engine, agent)
}

pub(super) struct Shown {
    pub rect: Rect,
    pub label: Option<String>,
    pub toggled: Option<egui::accesskit::Toggled>,
}

pub(super) struct Screen {
    ctx: Context,
    size: Vec2,
}

impl Screen {
    pub(super) fn new(size: Vec2) -> Self {
        let ctx = Context::default();
        super::kit::font::install(&ctx);
        ctx.enable_accesskit();
        Self { ctx, size }
    }

    /// Draw one frame after `events`; every named control it drew.
    pub(super) fn frame(
        &self,
        events: Vec<Event>,
        draw: impl FnMut(&mut Ui),
    ) -> BTreeMap<String, Shown> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events,
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, draw);
        output.textures_delta.clear();
        let update = output.platform_output.accesskit_update.expect("accesskit");
        update
            .nodes
            .iter()
            .filter_map(|(_, node)| {
                let b = node.bounds()?;
                let shown = Shown {
                    rect: Rect::from_min_max(
                        pos2(b.x0 as f32, b.y0 as f32),
                        pos2(b.x1 as f32, b.y1 as f32),
                    ),
                    label: node.label().or(node.value()).map(str::to_owned),
                    toggled: node.toggled(),
                };
                Some((node.author_id()?.to_owned(), shown))
            })
            .collect()
    }
}

pub(super) fn press(at: Pos2) -> Vec<Event> {
    vec![Event::PointerMoved(at), button(at, true)]
}

pub(super) fn release(at: Pos2) -> Vec<Event> {
    vec![button(at, false)]
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    }
}
