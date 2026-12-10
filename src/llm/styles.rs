// ─── llm/styles.rs ────────────────────────────────────────────────────────────
// The style catalogue: what a genre asks for (tempo, key, line-up,
// character, a bar to start from).  Loaded once from `styles.json` in the
// working directory, else from the copy built into the app.  Agents read it
// through the `find_styles` tool.

use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

static STYLE_CATALOG: OnceLock<StyleCatalog> = OnceLock::new();

const DEFAULT_JSON: &str = include_str!("../../styles.json");

// ─── Types ────────────────────────────────────────────────────────────────────

/// Drum + bass seed pattern for a style — used as a seed suggestion in the prompt.
/// Arrays can be any length (typically 16 or 32 steps). The LLM adapts to the active step count.
/// All fields are optional; absent voices are left at the model's discretion.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct SeedPatterns {
    /// 0/1 array for 808-style kick.
    #[serde(default)]
    pub kick: Vec<u8>,
    /// 0/1 array for 808-style snare.
    #[serde(default)]
    pub snare: Vec<u8>,
    /// 0/1 array for closed hi-hat.
    #[serde(default)]
    pub hihat: Vec<u8>,
    /// 0/1 array for bass sequencer gate (which steps trigger bass).
    #[serde(default)]
    pub bass_steps: Vec<u8>,
    /// MIDI note array for bass sequencer (0 = not used on that step).
    #[serde(default)]
    pub bass_notes: Vec<u8>,
}

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

fn midi_name(n: u8) -> String {
    let oct = (n as i32 / 12) - 1;
    format!("{}{}", NOTE_NAMES[(n as usize) % 12], oct)
}

impl SeedPatterns {
    pub fn is_empty(&self) -> bool {
        self.kick.is_empty()
            && self.snare.is_empty()
            && self.hihat.is_empty()
            && self.bass_steps.is_empty()
    }

    /// Render as compact lines for prompt injection.
    pub fn to_prompt_lines(&self) -> String {
        let fmt_bits = |v: &[u8]| -> String {
            let s: Vec<&str> = v.iter().map(|x| if *x == 1 { "1" } else { "0" }).collect();
            format!("[{}]", s.join(","))
        };
        let mut lines = Vec::new();
        if !self.kick.is_empty() {
            lines.push(format!("kick:       {}", fmt_bits(&self.kick)));
        }
        if !self.snare.is_empty() {
            lines.push(format!("snare:      {}", fmt_bits(&self.snare)));
        }
        if !self.hihat.is_empty() {
            lines.push(format!("hihat:      {}", fmt_bits(&self.hihat)));
        }
        if !self.bass_steps.is_empty() {
            lines.push(format!("bass_steps: {}", fmt_bits(&self.bass_steps)));
        }
        if !self.bass_notes.is_empty() {
            // Show both MIDI ints and note names side by side
            let nums: Vec<String> = self.bass_notes.iter().map(|n| n.to_string()).collect();
            let names: Vec<String> = self
                .bass_notes
                .iter()
                .zip(self.bass_steps.iter().chain(std::iter::repeat(&1u8)))
                .map(|(&n, &s)| {
                    if s == 1 {
                        midi_name(n)
                    } else {
                        "..".to_string()
                    }
                })
                .collect();
            lines.push(format!(
                "bass_notes: [{}]  ({})",
                nums.join(","),
                names.join(" ")
            ));
        }
        lines.join("\n")
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Style {
    pub id: String,
    pub name: String,
    /// Words a request for this style may use.
    pub keywords: Vec<String>,
    pub bpm_range: String,
    /// The tonic that suits the genre (0 = C ... 11 = B).
    #[serde(default)]
    pub suggested_root: Option<u8>,
    #[serde(default)]
    pub suggested_scale: Option<String>,
    /// The line-up: what each track of a typical piece in this style is for.
    #[serde(default)]
    pub tracks: Vec<String>,
    /// The effects the style leans on.
    #[serde(default)]
    pub effects: Vec<String>,
    /// What makes the style: sound, rhythm and how its parts are written.
    #[serde(default)]
    pub brief: String,
    /// One bar to start from (optional).
    #[serde(default)]
    pub seed_patterns: SeedPatterns,
}

impl Style {
    /// The style as an agent reads it: tempo, key, line-up, character, and
    /// a bar to start from.
    pub fn sheet(&self) -> String {
        let key = match (self.suggested_root, &self.suggested_scale) {
            (Some(root), Some(scale)) => format!(", {} {scale}", NOTE_NAMES[root as usize % 12]),
            _ => String::new(),
        };
        let mut out = format!(
            "{} ({}): {} BPM{key}.\n",
            self.name, self.id, self.bpm_range
        );
        if !self.tracks.is_empty() {
            out += &format!("Tracks: {}.\n", self.tracks.join(", "));
        }
        if !self.effects.is_empty() {
            out += &format!("Effects: {}.\n", self.effects.join(", "));
        }
        out += &format!("{}\n", self.brief.trim());
        if !self.seed_patterns.is_empty() {
            out += &format!(
                "A bar of sixteenths to start from (1 = a hit):\n{}\n",
                self.seed_patterns.to_prompt_lines()
            );
        }
        out
    }
}

pub struct StyleCatalog(Vec<Style>);

impl StyleCatalog {
    pub fn get() -> &'static StyleCatalog {
        STYLE_CATALOG.get_or_init(|| {
            let json =
                std::fs::read_to_string("styles.json").unwrap_or_else(|_| DEFAULT_JSON.to_string());
            let styles: Vec<Style> = serde_json::from_str(&json).unwrap_or_else(|e| {
                log::warn!("styles.json parse error: {e} - using embedded defaults");
                serde_json::from_str(DEFAULT_JSON).unwrap_or_default()
            });
            log::debug!("Style catalog loaded: {} styles", styles.len());
            StyleCatalog(styles)
        })
    }

    pub fn styles(&self) -> &[Style] {
        &self.0
    }

    /// What an agent asking for styles is told: the sheet of each style
    /// every word fits (up to three), otherwise one row per style.  No
    /// words fit every style.
    pub fn find(&self, query: Option<&str>) -> String {
        let words: Vec<String> = query
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        let fits = |style: &&Style| {
            let text = format!("{} {} {}", style.id, style.name, style.keywords.join(" "));
            let text = text.to_lowercase().replace('_', " ");
            words.iter().all(|word| text.contains(word))
        };
        let found: Vec<&Style> = self.0.iter().filter(fits).collect();
        let row =
            |style: &&Style| format!("{}  {} ({} BPM)", style.id, style.name, style.bpm_range);
        match found.len() {
            0 => "No style fits these words; null lists them all.".into(),
            1..=3 if !words.is_empty() => {
                let sheets: Vec<String> = found.iter().map(|style| style.sheet()).collect();
                sheets.join("\n")
            }
            _ => found.iter().map(row).collect::<Vec<_>>().join("\n"),
        }
    }

    pub fn find_by_id(&self, id: &str) -> Option<&Style> {
        self.0.iter().find(|s| s.id == id)
    }

    /// Resolve a free-text style identifier (typically from an LLM
    /// `SetStyle` action) to the canonical id stored in
    /// `LlmState.active_style`.  Lookup order:
    /// 1. Exact id match (`"drum_and_bass"`).
    /// 2. Case-insensitive id match (`"Drum_And_Bass"`).
    /// 3. Case-insensitive display-name match (`"Drum and Bass"`).
    ///
    /// Returns `None` when the catalog has no style under any of those
    /// keys — caller leaves `active_style` untouched.  Pure helper so
    /// the resolver logic is unit-testable.
    pub fn resolve_style_id(&self, query: &str) -> Option<String> {
        // Fast path: exact id match.
        if let Some(s) = self.find_by_id(query) {
            return Some(s.id.clone());
        }
        // Fallback: case-insensitive against id OR display name.
        let lo = query.to_lowercase();
        self.0
            .iter()
            .find(|s| s.id.to_lowercase() == lo || s.name.to_lowercase() == lo)
            .map(|s| s.id.clone())
    }
}
