// ─── ui/panels/tts.rs ─────────────────────────────────────────────────────────
// Rack module panel for Tts voice cards.
// Settings are per-module (stored in AppState.tts_modules).
//
// The panel can trigger speech two ways:
//   1. SAY — user types a line, we synthesise it immediately through
//      the speech model using this module's voice.
//   2. THEME / RHYME / SING — send a prompt to whichever agent
//      controls this TTS module (via control cable) and let it emit
//      an mc_line; the existing LLM → TTS pipeline handles playback.

use crate::state::TtsModuleState;
use crate::ui::{ImpulseApp, theme, widgets};

/// Mutate the TtsModuleState for `mid` inside `app`.
fn with_tts(app: &mut ImpulseApp, mid: u32, f: impl FnOnce(&mut TtsModuleState)) {
    if let Some(t) = app
        .state
        .write()
        .tts_modules
        .iter_mut()
        .find(|t| t.id == mid)
    {
        f(t);
    }
}

/// Find the agent that controls this TTS module (the source of the
/// Control-port cable terminating at the module).  Returns the agent's
/// persona name if exactly one controller exists — the routing target
/// used by `/api/prompt` / `LlmInput::Infer` dispatches.
fn controlling_agent(app: &ImpulseApp, tts_module_id: u32) -> Option<(u32, String)> {
    let s = app.state.read();
    let source_ids: Vec<u32> = s
        .rack
        .cables
        .iter()
        .filter(|c| {
            c.to.module_id == tts_module_id && c.from.kind == crate::state::PortKind::Control
        })
        .map(|c| c.from.module_id)
        .collect();
    for sid in source_ids {
        if let Some(a) = s.llm_agents.iter().find(|a| a.id == sid) {
            return Some((a.id, a.persona_name.clone()));
        }
    }
    None
}

/// Send a one-shot inference prompt to the agent controlling this TTS
/// module.  The agent's MC/DJ conversation mode causes it to emit an
/// mc_line which the LLM thread speaks through this module's voice.
fn ask_controller(app: &mut ImpulseApp, tts_module_id: u32, prompt: &str) {
    let Some((agent_id, _)) = controlling_agent(app, tts_module_id) else {
        return;
    };
    app.send_llm_infer(prompt.to_string(), true, Some(agent_id));
}

/// Read the current style's effective themes (user override + baseline)
/// so the ask-controller prompts can name them specifically.  Empty vec
/// if no active style, the style is `__custom__` / `__free__`, or it
/// has no themes defined.
fn active_style_themes(app: &ImpulseApp) -> Vec<String> {
    let s = app.state.read();
    let Some(ref id) = s.llm.active_style else {
        return vec![];
    };
    if id == "__custom__" || id == "__free__" {
        return vec![];
    }
    crate::state::effective_themes(&s, id)
}

pub fn draw_tts(app: &mut ImpulseApp, ui: &mut egui::Ui, module_id: u32) {
    // ── Ensure module state exists ──────────────────────────────────────────
    {
        let s = app.state.read();
        if !s.tts_modules.iter().any(|t| t.id == module_id) {
            drop(s);
            let tts = TtsModuleState::new(module_id);
            app.state.write().tts_modules.push(tts);
        }
    }

    // ── Snapshot ─────────────────────────────────────────────────────────────
    let (voice_ref, pitch_snap, volume, enabled, tts_state) = {
        let s = app.state.read();
        let t = s.tts_modules.iter().find(|t| t.id == module_id).unwrap();
        let mod_enabled = s
            .rack
            .modules
            .iter()
            .find(|m| m.id == module_id)
            .map(|m| m.enabled)
            .unwrap_or(false);
        (
            t.voice_ref.clone(),
            t.pitch_snap,
            t.volume,
            mod_enabled,
            t.clone(),
        )
    };

    if !enabled {
        ui.add_space(2.0);
        ui.label(
            egui::RichText::new("Module disabled")
                .monospace()
                .size(7.5)
                .color(theme::PIT),
        );
        return;
    }

    ui.add_space(3.0);
    widgets::section_header(ui, "SPEECH");

    // ── Status: speech is opt-in per module and needs the provider key ──────
    let cfg = crate::config::get();
    let voice = crate::state::tts_types::tts_voice(&cfg.tts_voices, &voice_ref);
    let (status, color) = if !app.tts_ready {
        ("SPEECH: NO API KEY".to_string(), theme::PIT)
    } else if let Some(voice) = voice {
        (format!("SPEECH: {}", voice.to_uppercase()), theme::CHALK)
    } else if voice_ref.is_empty() {
        ("SPEECH: OFF — pick a voice".to_string(), theme::PIT)
    } else {
        (
            format!("SPEECH: OFF — '{voice_ref}' is not a configured voice"),
            theme::PIT,
        )
    };
    ui.label(
        egui::RichText::new(status)
            .monospace()
            .size(7.0)
            .color(color),
    )
    .on_hover_text(
        "Each spoken line is a billed call to the speech model (tts_model in config.json).",
    );

    let small_label = |text: &str| {
        egui::RichText::new(text)
            .monospace()
            .size(8.0)
            .color(theme::SMOKE)
    };

    ui.horizontal_wrapped(|ui| {
        let mut pitch = tts_state.pitch_st;
        let mut drive = tts_state.mic_drive;
        let mut room = tts_state.room_mix;
        let mut backing = tts_state.music_duck;
        if ui
            .add(egui::Slider::new(&mut pitch, -12.0..=12.0).text("PITCH"))
            .changed()
        {
            with_tts(app, module_id, |t| t.pitch_st = pitch);
        }
        if ui
            .add(egui::Slider::new(&mut drive, 0.0..=1.0).text("MIC DRIVE"))
            .changed()
        {
            with_tts(app, module_id, |t| t.mic_drive = drive);
        }
        if ui
            .add(egui::Slider::new(&mut room, 0.0..=0.6).text("ROOM"))
            .changed()
        {
            with_tts(app, module_id, |t| t.room_mix = room);
        }
        if ui
            .add(egui::Slider::new(&mut backing, 0.0..=1.0).text("BACKING"))
            .changed()
        {
            with_tts(app, module_id, |t| t.music_duck = backing);
        }
    });

    // ── Voice selector: OFF + the configured voices ─────────────────────────
    ui.horizontal_wrapped(|ui| {
        ui.label(small_label("VOICE"));
        let options = std::iter::once("").chain(cfg.tts_voices.iter().map(String::as_str));
        for name in options {
            let active = name == voice_ref;
            let col = if active { theme::CHALK } else { theme::IRON };
            let fill = if active {
                egui::Color32::from_gray(50)
            } else {
                egui::Color32::TRANSPARENT
            };
            let label = if name.is_empty() {
                "OFF".to_string()
            } else {
                name.to_uppercase()
            };
            if ui
                .add(
                    egui::Button::new(egui::RichText::new(label).monospace().size(7.5).color(col))
                        .fill(fill)
                        .min_size(egui::vec2(0.0, 14.0)),
                )
                .clicked()
            {
                let val = name.to_string();
                with_tts(app, module_id, |t| t.voice_ref = val);
            }
        }
    });

    ui.add_space(2.0);
    widgets::section_header(ui, "Speak");

    // ── Direct user input + SAY ──────────────────────────────────────────────
    // Per-module text buffer stored in egui memory — doesn't need to persist
    // across sessions and we don't want to pollute TtsModuleState with UI
    // state.  Key by module_id so each TTS module has its own line.
    let mem_id = egui::Id::unique(("tts_say_input", module_id));
    let mut line: String = ui
        .ctx()
        .data(|d| d.get_temp::<String>(mem_id))
        .unwrap_or_default();
    let mut input_changed = false;
    // Resolve controller now so the empty-SAY fallback can prompt it.
    let controller_for_say = controlling_agent(app, module_id);
    ui.horizontal(|ui| {
        let resp = ui.add(
            egui::TextEdit::singleline(&mut line)
                .hint_text("speak this… (empty + SAY = improvise)")
                .desired_width(ui.available_width() - 36.0)
                .font(egui::FontId::monospace(8.0)),
        );
        input_changed = resp.changed() || resp.lost_focus();
        let enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let clicked = ui
            .small_button(egui::RichText::new("SAY").monospace().size(7.5))
            .on_hover_text(
                "With text: speak it immediately through this module's voice.\n\
                 Empty: ask the controlling agent to improvise something\n\
                 that fits its persona (rhyme, shout, sung hook, bleep…).",
            )
            .clicked();
        if (enter_pressed || clicked) && !line.is_empty() {
            // Normal path — type a line, synthesise it.
            let say_line = format!("► {}", line); // U+25BA speaking marker
            app.log_text.push_str(&say_line);
            app.log_text.push('\n');
            log::info!("{}", say_line);
            crate::llm::speak_tts(&line, &tts_state, &app.tts_tx);
        } else if clicked && line.is_empty() {
            // Empty SAY → fall through to the controlling agent.  The
            // prompt leaves the form open ("rhyme / sung hook / shout /
            // bleep") so personas like ROBOT can pick bleep-bloop and a
            // jump-up MC can pick a rave shout.  Themes from the active
            // style land alongside so the line stays in character.
            if let Some((agent_id, _persona)) = controller_for_say.as_ref() {
                let themes = active_style_themes(app);
                let theme_hint = if themes.is_empty() {
                    String::new()
                } else {
                    format!(" Themes: {}.", themes.join(", "))
                };
                let prompt = format!(
                    "Improvise one short line that fits YOUR persona — a rhyme, \
                     a shout, a sung hook, a robotic bleep-bloop, whatever is \
                     most in character.  One line only, peak-time energy.{}",
                    theme_hint
                );
                app.send_llm_infer(prompt, true, Some(*agent_id));
            }
        }
    });
    if input_changed {
        ui.ctx().data_mut(|d| d.insert_temp(mem_id, line.clone()));
    }

    // ── Ask-controller buttons ──────────────────────────────────────────────
    // Pull the controlling agent + active-style themes so the prompts can
    // nudge the agent toward on-theme lines.
    let controller = controlling_agent(app, module_id);
    let themes = active_style_themes(app);
    let theme_hint = if themes.is_empty() {
        String::new()
    } else {
        format!(" Themes: {}.", themes.join(", "))
    };

    ui.horizontal(|ui| {
        ui.label(small_label("ASK"));
        let has_controller = controller.is_some();
        ui.add_enabled_ui(has_controller, |ui| {
            if ui
                .add(
                    egui::Button::new(egui::RichText::new("THEME").monospace().size(7.5))
                        .min_size(egui::vec2(0.0, 14.0)),
                )
                .on_hover_text(
                    "Ask the controlling agent for a short on-theme shout.\n\
                     The agent's mc_line is auto-played through this TTS.",
                )
                .clicked()
            {
                ask_controller(
                    app,
                    module_id,
                    &format!(
                        "Drop a single short on-theme shout-out, one line, peak energy.{}",
                        theme_hint
                    ),
                );
            }
            if ui
                .add(
                    egui::Button::new(egui::RichText::new("RHYME").monospace().size(7.5))
                        .min_size(egui::vec2(0.0, 14.0)),
                )
                .on_hover_text("Ask the controlling agent for a rhyming couplet on theme")
                .clicked()
            {
                ask_controller(
                    app,
                    module_id,
                    &format!(
                        "Drop a single short rhyming couplet, peak-time energy, on theme.{}",
                        theme_hint
                    ),
                );
            }
            if ui
                .add(
                    egui::Button::new(egui::RichText::new("SING").monospace().size(7.5))
                        .min_size(egui::vec2(0.0, 14.0)),
                )
                .on_hover_text("Ask the controlling agent for a short singable hook")
                .clicked()
            {
                ask_controller(
                    app,
                    module_id,
                    &format!(
                        "Drop a single short singable hook line, melodic, on theme.{}",
                        theme_hint
                    ),
                );
            }
        });
    });
    if let Some((_, ref persona)) = controller {
        ui.label(
            egui::RichText::new(format!("controller: {}", persona))
                .monospace()
                .size(7.0)
                .color(theme::ASH),
        );
    } else {
        ui.label(
            egui::RichText::new("No controlling agent — wire a control cable from an MC agent")
                .monospace()
                .size(7.0)
                .color(theme::PIT),
        );
    }

    ui.add_space(2.0);
    widgets::section_header(ui, "Synth");

    // Fixed label column width so the value widgets below align into a
    // tidy vertical stack.  Eyeballed at 84px — wide enough for the
    // longest label ("TEMPERATURE") at 8pt monospace.
    let label_w: f32 = 84.0;
    let labelled_row = |ui: &mut egui::Ui, text: &str, body: &mut dyn FnMut(&mut egui::Ui)| {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(label_w, 14.0), egui::Sense::hover());
            ui.painter().text(
                rect.left_center(),
                egui::Align2::LEFT_CENTER,
                text,
                egui::FontId::monospace(8.0),
                theme::SMOKE,
            );
            body(ui);
        });
    };

    // ── Volume — modulatable via the TtsVolume LFO target ──────────────
    labelled_row(ui, "VOLUME", &mut |ui| {
        let mut v = volume;
        if ui
            .add(egui::DragValue::new(&mut v).range(0.0..=1.5).speed(0.01))
            .changed()
        {
            with_tts(app, module_id, |t| t.volume = v);
        }
    });

    ui.add_space(3.0);
    widgets::section_header(ui, "FX");

    // ── Pitch snap — same label-aligned row as the Synth controls ──────────
    labelled_row(ui, "PITCH SNAP", &mut |ui| {
        let mut ps = pitch_snap;
        if widgets::toggle_button(ui, if ps { "ON" } else { "OFF" }, &mut ps) {
            with_tts(app, module_id, |t| t.pitch_snap = ps);
        }
    });
    ui.label(
        egui::RichText::new("snap voice to nearest in-key note")
            .monospace()
            .size(7.0)
            .color(theme::PIT),
    );
}
