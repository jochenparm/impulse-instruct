//! Searchable library rows, assembled off the window thread.
use std::{path::Path, sync::Arc, time::SystemTime};

use crate::{
    api::engine::EngineApi,
    engine::registry::{self, Entry},
    library,
    llm::styles::StyleCatalog,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Instruments,
    Effects,
    Sounds,
    Presets,
    Styles,
    Projects,
    Files,
}

impl Group {
    pub(super) const ALL: [Self; 7] = [
        Self::Instruments,
        Self::Effects,
        Self::Sounds,
        Self::Presets,
        Self::Styles,
        Self::Projects,
        Self::Files,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Instruments => "Instruments",
            Self::Effects => "Effects",
            Self::Sounds => "Sounds",
            Self::Presets => "Presets",
            Self::Styles => "Styles",
            Self::Projects => "Projects",
            Self::Files => "Files",
        }
    }

    pub(super) fn icon(self) -> super::Icon {
        use super::Icon;
        match self {
            Self::Instruments => Icon::Instrument,
            Self::Effects => Icon::Effect,
            Self::Sounds => Icon::Sound,
            Self::Presets => Icon::Preset,
            Self::Styles => Icon::Style,
            Self::Projects => Icon::Project,
            Self::Files => Icon::Folder,
        }
    }

    pub(super) fn plugin(self) -> bool {
        matches!(self, Self::Instruments | Self::Effects)
    }
}

pub(super) struct Item {
    pub group: Group,
    pub midi_effect: bool,
    pub key: String,
    pub name: String,
    pub description: String,
    pub format: String,
    pub tags: Vec<String>,
    search: String,
}

impl Item {
    pub(super) fn new(
        group: Group,
        key: &str,
        name: &str,
        description: String,
        format: &str,
        tags: Vec<String>,
    ) -> Self {
        let search = format!(
            "{} {name} {description} {format} {key} {}",
            group.name(),
            tags.join(" ")
        )
        .to_lowercase();
        Self {
            group,
            midi_effect: false,
            key: key.into(),
            name: name.into(),
            description,
            format: format.to_uppercase(),
            tags,
            search,
        }
    }

    pub(super) fn matches(&self, words: &[&str]) -> bool {
        words.iter().all(|word| self.search.contains(word))
    }

    pub(super) fn id(&self) -> String {
        format!(
            "browser.{}.{}",
            self.group.name().to_ascii_lowercase(),
            self.key
        )
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    pub items: Vec<Item>,
    pub error: Option<String>,
    // Library writers publish a new file via rename. Watch only the containing
    // directories until a write or an explicit Refresh calls for a full read.
    modified: [Option<SystemTime>; 3],
    plugins: Arc<Vec<Entry>>,
}

pub(super) fn read(engine: &EngineApi, previous: Option<&Arc<Catalog>>) -> Arc<Catalog> {
    let modified = ["sounds", "sounds/presets", "projects"].map(|dir| {
        std::fs::metadata(engine.data_dir.join(dir))
            .and_then(|m| m.modified())
            .ok()
    });
    let plugins = engine.registry.list();
    if let Some(old) = previous
        && old.modified == modified
        && Arc::ptr_eq(&old.plugins, &plugins)
    {
        return old.clone();
    }
    let mut items = Vec::new();
    for plugin in plugins.iter() {
        let group = if plugin.desc.is_instrument {
            Group::Instruments
        } else {
            Group::Effects
        };
        let mut item = Item::new(
            group,
            &plugin.key,
            &plugin.desc.name,
            plugin.desc.vendor.clone(),
            registry::format_name(plugin.format),
            if plugin.desc.is_midi_effect {
                vec!["MIDI effect".into()]
            } else {
                Vec::new()
            },
        );
        item.midi_effect = plugin.desc.is_midi_effect;
        items.push(item);
    }
    items.extend(sounds(&engine.data_dir, &plugins));
    for style in StyleCatalog::get().styles() {
        items.push(Item::new(
            Group::Styles,
            &style.id,
            &style.name,
            format!("{} BPM", style.bpm_range),
            "",
            style.keywords.clone(),
        ));
    }
    let mut error = None;
    if let Some(projects) = &engine.projects {
        match projects.list() {
            Ok(projects) => items.extend(projects.into_iter().map(|p| {
                Item::new(
                    Group::Projects,
                    &p.name,
                    &p.name,
                    String::new(),
                    "",
                    Vec::new(),
                )
            })),
            Err(why) => error = Some(why),
        }
    }
    for (key, name, kind) in [
        ("import", "Import project…", "kmproj"),
        ("export", "Export project copy…", "kmproj"),
        ("midi", "MIDI files", "mid"),
        ("audio", "Audio export", "wav"),
    ] {
        items.push(Item::new(
            Group::Files,
            key,
            name,
            String::new(),
            kind,
            Vec::new(),
        ));
    }
    items.sort_by_cached_key(|row| (row.group as usize, row.name.to_lowercase()));
    Arc::new(Catalog {
        items,
        error,
        modified,
        plugins,
    })
}

fn sounds(home: &Path, plugins: &[Entry]) -> Vec<Item> {
    library::sounds(home)
        .into_iter()
        .map(|listed| {
            let sound = listed.sound;
            let group = if listed.kept.is_some() {
                Group::Sounds
            } else {
                Group::Presets
            };
            let plugin = plugins.iter().find(|p| p.key == sound.plugin);
            let format = plugin.map_or("", |p| registry::format_name(p.format));
            let name = plugin.map_or(sound.plugin.as_str(), |p| p.desc.name.as_str());
            let mut description = vec![name];
            if !sound.role.is_empty() {
                description.push(&sound.role);
            }
            if !sound.author.is_empty() {
                description.push(&sound.author);
            }
            Item::new(
                group,
                &listed.id,
                &sound.name,
                description.join(" · "),
                format,
                sound.tags,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search_combines_format_source_and_tags_across_the_same_row() {
        let sound = Item::new(
            Group::Sounds,
            "round",
            "Round sub",
            "Sine · Bassist".into(),
            "CLAP",
            vec!["warm".into()],
        );
        assert!(sound.matches(&["round", "clap", "bassist", "warm"]));
        assert!(!sound.matches(&["round", "pad"]));
    }
}
