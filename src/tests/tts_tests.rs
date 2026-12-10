// ─── tests/tts_tests.rs ──────────────────────────────────────────────────────
// Speech through the Realtime API: the wire format (pure) and one billed
// live check.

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
