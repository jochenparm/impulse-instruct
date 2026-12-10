// ─── tests/style_sheet_tests.rs ───────────────────────────────────────────────
// The style catalogue as agents read it: every style names a line-up in
// words of this app, and find_styles answers with sheets or rows.

use serde_json::json;

use crate::agent::tools::{PluginInfo, Stage, World, player_tools, producer_tools, run_tool};
use crate::command::{Author, Session};
use crate::llm::chat::ToolCall;
use crate::llm::styles::StyleCatalog;

#[test]
fn every_style_names_a_line_up_and_nothing_of_the_old_synthesizer() {
    let styles = StyleCatalog::get().styles();
    assert_eq!(styles.len(), 29);
    for style in styles {
        assert!(!style.tracks.is_empty(), "{} has no tracks", style.id);
        assert!(style.brief.len() > 100, "{} has no brief", style.id);
        // No parameter of a built-in voice, no value on its scale, no em dash.
        let sheet = format!(
            "{} {} {}",
            style.brief,
            style.tracks.join(", "),
            style.effects.join(", ")
        );
        let old_name = sheet
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|word| word.contains('_'));
        assert!(!old_name, "{}: {sheet}", style.id);
        for gone in ["AN1X", "an1x", "\u{2014}", " 0."] {
            assert!(!sheet.contains(gone), "{} still says {gone:?}", style.id);
        }
    }
}

#[test]
fn a_style_reads_as_tempo_key_line_up_character_and_a_bar() {
    let dub = StyleCatalog::get().find_by_id("dub_techno").unwrap();
    let sheet = dub.sheet();
    assert!(
        sheet.starts_with(
            "Dub Techno (dub_techno): 120–126 BPM, A dorian.\n\
             Tracks: bass, drums (808-style kit).\n\
             Effects: delay, reverb, tape saturation, chorus.\n\
             Dub Techno 120–126 BPM. Hypnotic minimalism."
        ),
        "{sheet}"
    );
    assert!(
        sheet.contains(
            "A bar of sixteenths to start from (1 = a hit):\nkick:       [1,0,0,0,1,0,0,0"
        ),
        "{sheet}"
    );
}

#[test]
fn styles_are_found_by_words_as_sheets_or_rows() {
    let catalog = StyleCatalog::get();
    // No words: one row for every style.
    let all = catalog.find(None);
    assert_eq!(all.lines().count(), 29);
    assert!(
        all.contains("dub_techno  Dub Techno (120–126 BPM)"),
        "{all}"
    );
    // Words that fit one style: its sheet.
    let one = catalog.find(Some("Dub  techno"));
    assert!(
        one.starts_with("Dub Techno (dub_techno): 120–126 BPM"),
        "{one}"
    );
    assert!(one.contains("Tracks: "));
    // A keyword counts, and so does the id with its underscore read as a space.
    assert!(
        catalog
            .find(Some("phuture"))
            .starts_with("Classic Acid (acid_classic)")
    );
    assert!(
        catalog
            .find(Some("drum and bass"))
            .contains("(drum_and_bass)")
    );
    // Too many to print whole: rows.
    let many = catalog.find(Some("techno"));
    assert!(
        many.lines().count() > 3 && !many.contains("Tracks:"),
        "{many}"
    );
    assert_eq!(
        catalog.find(Some("polka")),
        "No style fits these words; null lists them all."
    );
}

#[test]
fn both_roles_can_ask_for_a_style() {
    for tools in [producer_tools(), player_tools()] {
        assert!(tools.iter().any(|t| t.name == "find_styles"));
    }
    let world = World {
        device_dir: std::path::Path::new("unused-device-profiles"),
        plugins: &[] as &[PluginInfo],
        params: &|_, _| None,
        players: &[],
        listen: &|_, _| Err("no engine".into()),
        insert_params: &|_| None,
        sounds: &[],
        projects: None,
    };
    let mut stage = Stage::new(Session::default(), Author::Agent("Producer".into()));
    let call = ToolCall {
        id: "c".into(),
        name: "find_styles".into(),
        args: json!({ "query": "gabber" }),
    };
    let result = run_tool(&mut stage, &world, &call);
    assert!(
        result.ok
            && result
                .content
                .starts_with("Gabber / Hardcore (gabber): 160–190 BPM"),
        "{}",
        result.content
    );
}
