// ─── tests/mod.rs ────────────────────────────────────────────────────────────
// Unit tests, one file per area; no network, no audio device, no display.

mod agent_tests;
mod analysis_tests;
mod api_cmd_tests;
mod api_engine_tests;
mod api_guard_tests;
mod audio_analysis_tests;
mod backend_tests;
mod chat_wire_tests;
mod command_tests;
mod conditional_trigger_tests;
mod conductor_tests;
mod digest_tests;
mod engine_tests;
mod history_tests;
mod limiter_tests;
mod midi_export_tests;
mod midi_import_tests;
mod midi_io_tests;
mod midi_loopback_tests;
mod music_api_tests;
mod music_tests;
mod piano_roll_tests;
mod render_tests;
mod rhythm_tests;
mod scene_tests;
mod secrets_tests;
mod seed_patterns_tests;
mod seq_aux_tests;
mod spectrum_onset_tests;
mod style_resolve_tests;
mod theme_color_tests;
mod tool_schema_tests;
mod transport_helpers_tests;
mod tts_tests;
mod turn_tests;
