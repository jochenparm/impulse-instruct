use super::*;
use crate::model::SongSlot;

pub(super) fn menu(
    ui: &mut Ui,
    p: &Project,
    view: &View,
    playing: bool,
    tick: u64,
    handle: &Handle,
) {
    let mut change = None;
    if named(
        ui.add_enabled(!p.song.slots.is_empty(), egui::Button::new("Play song")),
        "song.play",
    )
    .clicked()
    {
        handle.user("Play song", Command::PlaySong);
        ui.close();
    }
    let mut looped = p.song.looped;
    if named(ui.checkbox(&mut looped, "Loop"), "song.loop").changed() {
        change = Some(p.song.slots.clone());
    }
    let append = ui.menu_button("Add scene to chain", |ui| {
        for s in &p.scenes {
            if named(ui.button(&s.name), &format!("song.add-scene.{}", s.id.0)).clicked() {
                let mut slots = p.song.slots.clone();
                slots.push(SongSlot {
                    scene: s.id,
                    bars: 1,
                });
                change = Some(slots);
                ui.close();
            }
        }
    });
    named(append.response, "song.add-scene");
    let current = view
        .session
        .perf
        .song
        .as_ref()
        .filter(|s| !s.timeline && playing && tick >= s.start)
        .and_then(|s| {
            p.song
                .slot_at((tick - s.start) / u64::from(p.tempo.bar_ticks()))
        });
    ScrollArea::vertical()
        .max_height(t::DETAIL_HEIGHT)
        .show(ui, |ui| {
            for (i, s) in p.song.slots.iter().enumerate() {
                let name = p
                    .scene(s.scene)
                    .map_or("Missing scene", |s| s.name.as_str());
                ui.horizontal(|ui| {
                    let prefix = if current == Some(i) {
                        "Playing · "
                    } else {
                        ""
                    };
                    named(
                        ui.label(format!("{prefix}{} · {name}", i + 1)),
                        &format!("song.slot.{i}"),
                    );
                    let mut bars = s.bars;
                    if named(
                        ui.add(
                            egui::DragValue::new(&mut bars)
                                .range(1..=u16::MAX)
                                .suffix(" bars"),
                        ),
                        &format!("song.slot.{i}.bars"),
                    )
                    .changed()
                    {
                        let mut slots = p.song.slots.clone();
                        slots[i].bars = bars;
                        change = Some(slots);
                    }
                    for (offset, label, enabled) in [
                        (-1, "Earlier", i > 0),
                        (1, "Later", i + 1 < p.song.slots.len()),
                    ] {
                        if named(
                            ui.add_enabled(enabled, egui::Button::new(label)),
                            &format!("song.slot.{i}.{}", label.to_lowercase()),
                        )
                        .clicked()
                        {
                            let mut slots = p.song.slots.clone();
                            slots.swap(i, i.saturating_add_signed(offset));
                            change = Some(slots);
                        }
                    }
                    if named(ui.button("Remove"), &format!("song.slot.{i}.remove")).clicked() {
                        let mut slots = p.song.slots.clone();
                        slots.remove(i);
                        change = Some(slots);
                    }
                });
            }
        });
    if let Some(slots) = change {
        handle.user("Edit song chain", Command::SetSong { slots, looped });
    }
}
