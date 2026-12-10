// ─── tests/tts_tests.rs ───────────────────────────────────────────────────────
// Tests for TTS module lifecycle, cable routing, and per-module state.

use crate::state::*;

#[test]
fn default_rack_creates_tts_module_state() {
    let s = AppState::default();
    let tts_modules: Vec<_> = s
        .rack
        .modules
        .iter()
        .filter(|m| m.kind == ModuleKind::Tts)
        .collect();
    // Default rack has a Tts module
    assert!(
        !tts_modules.is_empty(),
        "default rack should have a TTS module"
    );
    // Each TTS rack module should have a corresponding TtsModuleState
    for m in &tts_modules {
        assert!(
            s.tts_modules.iter().any(|t| t.id == m.id),
            "TTS module {} should have a TtsModuleState",
            m.id
        );
    }
}

#[test]
fn tts_module_state_defaults() {
    let tts = TtsModuleState::new(42);
    assert_eq!(tts.id, 42);
    assert_eq!(
        tts.voice_ref, "",
        "a new module has no voice: speech is opt-in"
    );
    assert!(!tts.pitch_snap);
}

#[test]
fn tts_module_removed_with_rack_module() {
    let mut s = AppState::default();
    let id = s.rack.add_module(ModuleKind::Tts);
    s.tts_modules.push(TtsModuleState::new(id));
    assert!(s.tts_modules.iter().any(|t| t.id == id));
    // Simulate removal (as done in API)
    s.rack.remove_module(id);
    s.tts_modules.retain(|t| t.id != id);
    assert!(!s.tts_modules.iter().any(|t| t.id == id));
}

#[test]
fn tts_modules_cleared_on_rack_reset() {
    let mut s = AppState::default();
    let id = s.rack.add_module(ModuleKind::Tts);
    s.tts_modules.push(TtsModuleState::new(id));
    assert!(!s.tts_modules.is_empty());
    // Simulate rack reset (keep only core modules)
    let keep: Vec<u32> = s
        .rack
        .modules
        .iter()
        .filter(|m| {
            matches!(
                m.kind,
                ModuleKind::StepSequencer | ModuleKind::MasterOutput | ModuleKind::LlmConsole
            )
        })
        .map(|m| m.id)
        .collect();
    s.rack.modules.retain(|m| keep.contains(&m.id));
    s.rack
        .cables
        .retain(|c| keep.contains(&c.from.module_id) && keep.contains(&c.to.module_id));
    s.tts_modules.clear();
    assert!(s.tts_modules.is_empty());
}

#[test]
fn agent_finds_tts_via_control_cable() {
    let mut s = AppState::default();
    // Add an agent
    let agent_id = s.rack.add_module(ModuleKind::LlmAgent);
    // Add a TTS module
    let tts_id = s.rack.add_module(ModuleKind::Tts);
    let mut tts_state = TtsModuleState::new(tts_id);
    tts_state.volume = 0.7;
    s.tts_modules.push(tts_state);
    // Wire agent -> TTS via control cable
    s.rack.connect_control(agent_id, tts_id);
    // Find TTS module via cable routing (same logic as llm/mod.rs)
    let found = s.rack.cables.iter().find_map(|c| {
        if c.from.module_id == agent_id && c.from.kind == PortKind::Control {
            let target = c.to.module_id;
            if s.rack
                .modules
                .iter()
                .any(|m| m.id == target && m.kind == ModuleKind::Tts && m.enabled)
            {
                s.tts_modules.iter().find(|t| t.id == target)
            } else {
                None
            }
        } else {
            None
        }
    });
    assert!(found.is_some(), "should find TTS module via cable");
    assert!((found.unwrap().volume - 0.7).abs() < 0.01);
}

#[test]
fn agent_without_tts_cable_finds_nothing() {
    let mut s = AppState::default();
    let agent_id = s.rack.add_module(ModuleKind::LlmAgent);
    let tts_id = s.rack.add_module(ModuleKind::Tts);
    s.tts_modules.push(TtsModuleState::new(tts_id));
    // NO cable wired — agent should not find TTS
    let found = s.rack.cables.iter().find_map(|c| {
        if c.from.module_id == agent_id && c.from.kind == PortKind::Control {
            let target = c.to.module_id;
            if s.rack
                .modules
                .iter()
                .any(|m| m.id == target && m.kind == ModuleKind::Tts)
            {
                s.tts_modules.iter().find(|t| t.id == target)
            } else {
                None
            }
        } else {
            None
        }
    });
    assert!(found.is_none(), "no cable = no TTS");
}

#[test]
fn disabled_tts_module_not_found() {
    let mut s = AppState::default();
    let agent_id = s.rack.add_module(ModuleKind::LlmAgent);
    let tts_id = s.rack.add_module(ModuleKind::Tts);
    s.tts_modules.push(TtsModuleState::new(tts_id));
    s.rack.connect_control(agent_id, tts_id);
    // Disable the TTS module
    if let Some(m) = s.rack.modules.iter_mut().find(|m| m.id == tts_id) {
        m.enabled = false;
    }
    let found = s.rack.cables.iter().find_map(|c| {
        if c.from.module_id == agent_id && c.from.kind == PortKind::Control {
            let target = c.to.module_id;
            if s.rack
                .modules
                .iter()
                .any(|m| m.id == target && m.kind == ModuleKind::Tts && m.enabled)
            {
                s.tts_modules.iter().find(|t| t.id == target)
            } else {
                None
            }
        } else {
            None
        }
    });
    assert!(found.is_none(), "disabled TTS module should not be found");
}

#[test]
fn multiple_tts_modules_agent_finds_wired_one() {
    let mut s = AppState::default();
    let agent_id = s.rack.add_module(ModuleKind::LlmAgent);
    let tts1 = s.rack.add_module(ModuleKind::Tts);
    let tts2 = s.rack.add_module(ModuleKind::Tts);
    let state1 = TtsModuleState::new(tts1);
    let state2 = TtsModuleState::new(tts2);
    s.tts_modules.push(state1);
    s.tts_modules.push(state2);
    // Wire agent to tts2 only
    s.rack.connect_control(agent_id, tts2);
    let found = s.rack.cables.iter().find_map(|c| {
        if c.from.module_id == agent_id && c.from.kind == PortKind::Control {
            let target = c.to.module_id;
            if s.rack
                .modules
                .iter()
                .any(|m| m.id == target && m.kind == ModuleKind::Tts && m.enabled)
            {
                s.tts_modules.iter().find(|t| t.id == target)
            } else {
                None
            }
        } else {
            None
        }
    });
    assert!(found.is_some());
    let tts = found.unwrap();
    assert_eq!(tts.id, tts2);
}

#[test]
fn tts_module_state_serializes() {
    let tts = TtsModuleState::new(7);
    let json = serde_json::to_string(&tts).unwrap();
    let back: TtsModuleState = serde_json::from_str(&json).unwrap();
    assert_eq!(back.id, 7);
    assert_eq!(back.voice_ref, "");
}

// ── Engine switch NeuTTS → Tts (2026-11) ─────────────────────────────
// Sessions and projects saved before the switch serialise the module kind as
// "NeuTts" and the LFO target as "NeuTtsVolume"; both must still load.

#[test]
fn legacy_neutts_module_kind_deserialises_to_tts() {
    let k: ModuleKind = serde_json::from_str("\"NeuTts\"").unwrap();
    assert_eq!(k, ModuleKind::Tts);
    // Older engines' aliases still hold too.
    let k: ModuleKind = serde_json::from_str("\"CoquiTts\"").unwrap();
    assert_eq!(k, ModuleKind::Tts);
    // New saves use the engine-neutral name.
    assert_eq!(serde_json::to_string(&ModuleKind::Tts).unwrap(), "\"Tts\"");
}

#[test]
fn legacy_neutts_volume_lfo_target_deserialises() {
    use crate::state::LfoTarget;
    let t: LfoTarget = serde_json::from_str("\"NeuTtsVolume\"").unwrap();
    assert_eq!(t, LfoTarget::TtsVolume);
}

#[test]
fn sanitize_tts_text_keeps_unicode_drops_control_and_caps_length() {
    use crate::llm::tts::sanitize_tts_text;
    // Non-ASCII survives (the old filter stripped umlauts to "Der Bass ist zurck").
    assert_eq!(
        sanitize_tts_text("Der Bass ist zurück!"),
        "Der Bass ist zurück!"
    );
    // Newlines/tabs become spaces; other control chars vanish; edges trimmed.
    assert_eq!(sanitize_tts_text("\n drop\tit\u{7}  "), "drop it");
    // 200-character cap counts chars, not bytes.
    let long: String = "ü".repeat(500);
    assert_eq!(sanitize_tts_text(&long).chars().count(), 200);
    assert_eq!(sanitize_tts_text(" \n\t "), "");
}

#[test]
fn jungle_setup_reuses_tts_and_enables_one_mc() {
    let mut state = AppState::default();
    state.llm.active_style = Some("jungle".into());
    let state = crate::llm::jungle_mc::configure(state);
    let count = state.tts_modules.len();
    let cables = state.rack.cables.len();
    let state = crate::llm::jungle_mc::configure(state);
    assert_eq!(state.tts_modules.len(), count);
    assert_eq!(state.rack.cables.len(), cables);
    assert_eq!(state.llm_agents[0].conversation_mode, ConversationMode::Mc);
    assert_eq!(
        state.tts_modules[0].voice_ref, "",
        "jungle setup wires the MC but never picks a (billed) voice for you"
    );
}

#[test]
fn jungle_mc_respects_transport_cooldown_mutes_and_overrides() {
    use crate::llm::jungle_mc::{configure, next_call};
    let mut state = AppState::default();
    state.llm.active_style = Some("jungle".into());
    let mut state = configure(state);
    state.sequencer.running = true;
    let aid = Some(state.llm_agents[0].id);
    let first = next_call(&state, aid, None, 0).unwrap();
    assert_eq!(first.0, effective_mc_lines(&state, "jungle")[0]);
    assert!(next_call(&state, aid, Some(89.0), 1).is_none());
    assert_ne!(first.0, next_call(&state, aid, Some(90.0), 1).unwrap().0);
    state.sequencer.running = false;
    assert!(next_call(&state, aid, None, 0).is_none());
    state.sequencer.running = true;
    state.llm_agents[0].conversation_mode = ConversationMode::Off;
    assert!(next_call(&state, aid, None, 0).is_none());
    state.llm_agents[0].conversation_mode = ConversationMode::Mc;
    state
        .rack
        .modules
        .iter_mut()
        .find(|m| m.id == first.1.id)
        .unwrap()
        .enabled = false;
    assert!(next_call(&state, aid, None, 0).is_none());
    state
        .rack
        .modules
        .iter_mut()
        .find(|m| m.id == first.1.id)
        .unwrap()
        .enabled = true;
    state.style_overrides.insert(
        "jungle".into(),
        StyleOverride {
            mc_lines: Some(vec![]),
            themes: None,
        },
    );
    assert!(next_call(&state, aid, None, 0).is_none());
    state.style_overrides.get_mut("jungle").unwrap().mc_lines = Some(vec!["Selector!".into()]);
    assert_eq!(next_call(&state, aid, None, 77).unwrap().0, "Selector!");
    state.rack.cables.retain(|c| c.to.module_id != first.1.id);
    assert!(next_call(&state, aid, None, 0).is_none());
}

#[test]
#[ignore = "bills one real Realtime speech call (OPENAI key from env or .env)"]
fn live_speech_reaches_the_audio_sink() {
    let (producer, mut consumer) = rtrb::RingBuffer::<f32>::new(48_000 * 20);
    let sink = crate::audio::TtsSink {
        tx: std::sync::Arc::new(parking_lot::Mutex::new(producer)),
        target_sr: 48_000,
    };
    let mut voice = TtsModuleState::new(1);
    voice.voice_ref = crate::config::get().tts_voices[0].clone();
    let before = crate::llm::backend::session_tokens();
    crate::llm::speak_tts("Junglist massive! Selector!", &voice, &sink);
    let start = std::time::Instant::now();
    while consumer.slots() == 0 && start.elapsed().as_secs() < 40 {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let _producer_guard = sink.tx.lock();
    let mut samples = Vec::new();
    while let Ok(sample) = consumer.pop() {
        samples.push(sample);
    }
    assert!(samples.len() > 4800, "no speech reached the audio sink");
    assert!(samples.iter().all(|s| s.is_finite()));
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    assert!(rms > 0.001, "synthesized speech is silent");
    let billed = crate::llm::backend::session_tokens() - before;
    assert!(billed > 0, "speech must count against the session budget");
    println!(
        "speech: {:.1} s, RMS={rms:.4}, {billed} tokens",
        samples.len() as f32 / 48_000.0
    );
}

#[test]
fn mc_mic_effects_add_grit_and_a_tail_without_master_clipping() {
    let sr = 48_000;
    let input: Vec<f32> = (0..24_000)
        .map(|i| (i as f32 * std::f32::consts::TAU * 220.0 / sr as f32).sin() * 0.2)
        .collect();
    let bypass = crate::llm::tts_effects::process_mic(&input, sr, 0.0, 0.0);
    assert_eq!(bypass, input);
    let driven = crate::llm::tts_effects::process_mic(&input, sr, 0.85, 0.22);
    assert!(driven.len() > input.len());
    assert!(driven.iter().all(|s| s.is_finite() && s.abs() <= 0.9));
    assert!(driven[input.len()..].iter().any(|s| s.abs() > 0.005));
    // Clipping the mic should add a third harmonic, rather than merely
    // turning up the original clean sine wave.
    let harmonic = |samples: &[f32]| {
        let mut real = 0.0;
        let mut imaginary = 0.0;
        for (i, sample) in samples[4800..19200].iter().enumerate() {
            let phase = i as f32 * std::f32::consts::TAU * 660.0 / sr as f32;
            real += sample * phase.cos();
            imaginary += sample * phase.sin();
        }
        (real * real + imaginary * imaginary).sqrt() / 14400.0
    };
    assert!(harmonic(&driven) > harmonic(&input) + 0.005);
    if let Ok(path) = std::env::var("MC_PREVIEW_INPUT") {
        let mut reader = hound::WavReader::open(path).unwrap();
        let sr = reader.spec().sample_rate;
        let input: Vec<f32> = reader
            .samples::<i16>()
            .map(|s| s.unwrap() as f32 / 32768.0)
            .collect();
        let lower = crate::llm::tts::resample_pitch_shift(&input, -2.0);
        let output = crate::llm::tts_effects::process_mic(&lower, sr, 0.85, 0.22);
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer =
            hound::WavWriter::create("target/jungle-audio-check/mc-driven.wav", spec).unwrap();
        for sample in output {
            writer
                .write_sample((sample * 0.8 * 32767.0) as i16)
                .unwrap();
        }
        writer.finalize().unwrap();
    }
}

#[test]
fn old_tts_sessions_keep_clean_defaults_and_jungle_preserves_the_backing() {
    let old: TtsModuleState = serde_json::from_value(serde_json::json!({"id":1})).unwrap();
    assert_eq!(
        (old.pitch_st, old.mic_drive, old.room_mix, old.music_duck),
        (0.0, 0.0, 0.0, 0.35)
    );
    let mut state = AppState::default();
    state.llm.active_style = Some("jungle".into());
    let state = crate::llm::jungle_mc::configure(state);
    let params = crate::audio::dsp::AudioParams::from_app_state(&state);
    assert_eq!(params.tts_music_duck, 1.0);
    assert_eq!(state.tts_modules[0].pitch_st, -2.0);
    assert_eq!(state.tts_modules[0].volume, 0.25);
    assert_eq!(state.tts_modules[0].mic_drive, 1.0);
}

#[test]
fn speech_bus_ignores_orphaned_settings_and_disabled_modules() {
    let mut state = AppState::default();
    state.llm.active_style = Some("jungle".into());
    let mut state = crate::llm::jungle_mc::configure(state);
    let mut orphan = TtsModuleState::new(u32::MAX);
    orphan.volume = 1.5;
    orphan.music_duck = 0.1;
    state.tts_modules.insert(0, orphan);
    let params = crate::audio::dsp::AudioParams::from_app_state(&state);
    assert_eq!(params.tts_voice_volume, 0.25);
    assert_eq!(params.tts_music_duck, 1.0);
    for module in &mut state.rack.modules {
        if module.kind == ModuleKind::Tts {
            module.enabled = false;
        }
    }
    let muted = crate::audio::dsp::AudioParams::from_app_state(&state);
    assert_eq!(muted.tts_voice_volume, 0.0);
    assert_eq!(muted.tts_music_duck, 1.0);
}

// ── Cloud speech (Realtime API): pure wire-format helpers ───────────────────

#[test]
fn module_speaks_only_with_a_configured_voice() {
    use crate::state::tts_types::tts_voice;
    let voices = vec!["marin".to_string(), "cedar".to_string()];
    assert_eq!(tts_voice(&voices, "cedar"), Some("cedar"));
    for silent in ["", "default", "mc", "Marin", "marin "] {
        assert_eq!(tts_voice(&voices, silent), None, "{silent:?}");
    }
    assert_eq!(tts_voice(&[], "marin"), None);
}

#[test]
fn unvoiced_module_does_not_speak_or_spend() {
    let (producer, consumer) = rtrb::RingBuffer::<f32>::new(1024);
    let sink = crate::audio::TtsSink {
        tx: std::sync::Arc::new(parking_lot::Mutex::new(producer)),
        target_sr: 48_000,
    };
    let before = crate::llm::backend::session_tokens();
    // Old sessions carry `mc`; a new module carries nothing.  Neither may
    // reach the network: this test would hang or bill if they did.
    for voice_ref in ["", "mc"] {
        let mut tts = TtsModuleState::new(1);
        tts.voice_ref = voice_ref.into();
        crate::llm::speak_tts("should stay silent", &tts, &sink);
    }
    assert_eq!(consumer.slots(), 0);
    assert_eq!(crate::llm::backend::session_tokens(), before);
}

#[test]
fn realtime_url_switches_scheme_and_carries_the_model() {
    use crate::llm::tts::realtime_url;
    assert_eq!(
        realtime_url("https://api.openai.com/v1/", "gpt-realtime-2.1-mini"),
        "wss://api.openai.com/v1/realtime?model=gpt-realtime-2.1-mini"
    );
    assert_eq!(
        realtime_url("http://127.0.0.1:9000/v1", "m"),
        "ws://127.0.0.1:9000/v1/realtime?model=m"
    );
}

#[test]
fn session_update_asks_for_audio_only_pcm_and_no_turn_detection() {
    let event = crate::llm::tts::session_update("marin", "read it");
    let session = &event["session"];
    assert_eq!(event["type"], "session.update");
    assert_eq!(session["type"], "realtime");
    assert_eq!(session["output_modalities"], serde_json::json!(["audio"]));
    assert_eq!(session["instructions"], "read it");
    assert!(session["audio"]["input"]["turn_detection"].is_null());
    assert_eq!(
        session["audio"]["output"],
        serde_json::json!({ "format": { "type": "audio/pcm", "rate": 24000 }, "voice": "marin" })
    );
    // The model is fixed by the URL and cannot be changed by this event.
    assert!(session.get("model").is_none());
}

#[test]
fn user_text_item_is_an_input_text_message() {
    let event = crate::llm::tts::user_text_item("SELECTOR!");
    assert_eq!(event["type"], "conversation.item.create");
    assert_eq!(event["item"]["type"], "message");
    assert_eq!(event["item"]["role"], "user");
    assert_eq!(
        event["item"]["content"],
        serde_json::json!([{ "type": "input_text", "text": "SELECTOR!" }])
    );
}

#[test]
fn speech_events_yield_audio_completion_and_failures() {
    use crate::llm::tts::{SpeechEvent, parse_speech_event};
    use serde_json::json;
    // "AAEC/w==" is the bytes 00 01 02 ff.
    assert_eq!(
        parse_speech_event(&json!({ "type": "response.output_audio.delta", "delta": "AAEC/w==" })),
        SpeechEvent::Audio(vec![0, 1, 2, 255])
    );
    assert_eq!(
        parse_speech_event(
            &json!({ "type": "response.output_audio.delta", "delta": "not base64!" })
        ),
        SpeechEvent::Other
    );
    assert_eq!(
        parse_speech_event(&json!({ "type": "response.done",
            "response": { "status": "completed", "usage": { "total_tokens": 321 } } })),
        SpeechEvent::Done(321)
    );
    for (event, needle) in [
        (
            json!({ "type": "response.done", "response": { "status": "failed",
            "status_details": { "error": { "message": "model overloaded" } } } }),
            "model overloaded",
        ),
        (
            json!({ "type": "response.done", "response": { "status": "incomplete",
            "status_details": { "reason": "content_filter" } } }),
            "content_filter",
        ),
        (
            json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "bad voice" } }),
            "bad voice",
        ),
    ] {
        match parse_speech_event(&event) {
            SpeechEvent::Failed(why) => assert!(why.contains(needle), "{why}"),
            other => panic!("expected a failure, got {other:?}"),
        }
    }
    assert_eq!(
        parse_speech_event(
            &json!({ "type": "response.output_audio_transcript.done", "transcript": "Selector!" })
        ),
        SpeechEvent::Transcript("Selector!".into())
    );
    for ignored in [
        "session.created",
        "session.updated",
        "response.output_audio_transcript.delta",
        "response.output_audio.done",
    ] {
        assert_eq!(
            parse_speech_event(&json!({ "type": ignored })),
            SpeechEvent::Other
        );
    }
}

#[test]
fn pcm16_converts_resamples_and_ignores_a_partial_frame() {
    use crate::llm::tts::pcm16_to_mono_f32;
    // i16 0, max, min as little-endian bytes, plus one stray byte.
    let pcm = [0x00, 0x00, 0xff, 0x7f, 0x00, 0x80, 0x55];
    let same = pcm16_to_mono_f32(&pcm, 1, 24_000, 24_000);
    assert_eq!(same.len(), 3);
    assert_eq!(same[0], 0.0);
    assert!(same[1] > 0.99 && same[2] < -0.99);
    // 24 kHz → 48 kHz doubles the sample count.
    assert_eq!(pcm16_to_mono_f32(&pcm, 1, 24_000, 48_000).len(), 6);
    // Stereo frames average to mono.
    let stereo = [0xff, 0x7f, 0x00, 0x80];
    let mono = pcm16_to_mono_f32(&stereo, 2, 24_000, 24_000);
    assert_eq!(mono.len(), 1);
    assert!(mono[0].abs() < 0.01);
    assert!(pcm16_to_mono_f32(&[], 1, 24_000, 48_000).is_empty());
}

#[test]
fn same_words_ignores_case_and_punctuation_but_not_wording() {
    use crate::llm::tts::same_words;
    assert!(same_words(
        "Junglist massive! Selector!",
        "junglist massive, selector"
    ));
    assert!(!same_words(
        "Junglist massive! Selector!",
        "Sure! Junglist massive, selector!"
    ));
}

#[test]
#[ignore = "bills one real Realtime speech call (OPENAI key from env or .env)"]
fn live_speech_reads_the_line_verbatim() {
    use crate::llm::tts::{realtime_speak, realtime_url, same_words};
    let cfg = crate::config::get();
    let (provider, model) = crate::config::provider_for(cfg, &cfg.tts_model).expect("tts_model");
    let key = crate::secrets::get(&provider.key_env).expect("speech provider key");
    let line = "Big up the selector, rewind that one!";
    let spoken = realtime_speak(
        &realtime_url(&provider.base_url, model),
        &key,
        &cfg.tts_voices[0],
        &cfg.tts_instructions,
        line,
    )
    .expect("speech call");
    println!(
        "asked: {line:?}\nsaid:  {:?}\n{} bytes of audio, {} tokens",
        spoken.transcript,
        spoken.pcm.len(),
        spoken.tokens
    );
    assert!(
        spoken.pcm.len() > 24_000,
        "less than half a second of audio"
    );
    assert!(
        same_words(&spoken.transcript, line),
        "the model did not read the line as written"
    );
}
