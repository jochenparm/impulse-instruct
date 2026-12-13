// ─── tests/mod.rs ────────────────────────────────────────────────────────────
// Unit tests, one file per area; no network, no audio device, no display.

use std::time::{Duration, Instant};

mod agent_device_tests;
mod agent_tests;
mod analysis_tests;
mod api_cmd_tests;
mod api_engine_tests;
mod api_guard_tests;
mod api_history_tests;
mod api_projects_tests;
mod audio_analysis_tests;
mod backend_tests;
mod capture_tests;
mod chat_wire_tests;
mod command_tests;
mod conditional_trigger_tests;
mod conductor_tests;
mod control_tests;
mod devices_tests;
mod digest_tests;
mod editing_tests;
pub(crate) mod engine_tests;
mod history_tests;
mod history_tree_tests;
mod jam_tests;
mod join_tests;
mod journal_crash_tests;
mod journal_safety_tests;
mod journal_tests;
mod library_tests;
mod limiter_tests;
mod link_runtime_tests;
mod marker_tests;
mod meter_tests;
mod midi_clock_sync_tests;
mod midi_device_tests;
mod midi_export_tests;
mod midi_import_tests;
mod midi_io_tests;
mod midi_lane_tests;
mod midi_loopback_tests;
mod midi_monitor_tests;
mod midi_playback_tests;
mod midi_router_tests;
mod midi_rules_tests;
mod midi_thru_tests;
mod mixer_tests;
mod modulation_tests;
mod music_api_tests;
mod music_tests;
mod piano_roll_tests;
mod profile_tests;
mod project_file_tests;
pub(crate) mod project_folder_tests;
mod project_fuzz_tests;
mod projects_tests;
mod recording_tests;
mod render_tests;
mod replay_tests;
mod rhythm_tests;
mod scale_tests;
mod scene_tests;
mod schedule_tests;
mod script_tests;
mod secrets_tests;
mod seed_patterns_tests;
mod senses_tests;
mod seq_aux_tests;
mod sounds_tests;
mod spectrum_onset_tests;
mod style_resolve_tests;
mod style_sheet_tests;
mod tempo_ramp_tests;
mod timeline_tests;
mod tool_schema_tests;
mod track_identity_tests;
mod transport_helpers_tests;
mod tts_tests;
mod turn_tests;
mod ui_probe_tests;
mod voice_tests;

/// Wait up to `limit` for `ok`.
fn wait_until(what: &str, limit: Duration, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
