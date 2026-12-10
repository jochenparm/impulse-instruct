//! The Producer's voice, and its ear for the user's.
//!
//! A line the Producer says is made by the speech model and played on a
//! track of its own (`Voice`, without an instrument), so that the track's
//! effects, fader and sends treat it like any other sound.  What the user
//! says while holding the talk key is transcribed and becomes a prompt.
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::outside::Gives;
use crate::audio::capture::Recording;
use crate::engine::pcm::PcmInput;
use crate::engine::supervisor::Supervisor;
use crate::llm::backend::{add_session_cost, session_spent_usd, within_budget};
use crate::llm::tts;
use crate::model::TrackId;

/// The name of the track speech is played on.
pub const TRACK: &str = "Voice";
/// Characters one spoken line may have: speech is billed by its length.
pub const LINE_MAX: usize = 300;
/// A clip shorter than this is a slip of the finger, not a request.
pub const SHORTEST_CLIP: f32 = 0.3;
/// What a prompt ends with when the user spoke it.
pub const SPOKEN: &str = "\n(The user said this aloud.)";
/// How long a track may take no sound before its input is asked for again.
const STALLED: Duration = Duration::from_secs(2);

/// Sound to play: mono samples at `rate`.
#[derive(Clone, Debug, PartialEq)]
pub struct Speech {
    pub samples: Vec<f32>,
    pub rate: u32,
}

/// Makes a line of speech from text, in a voice.
pub type Synth = Arc<dyn Fn(&str, &str) -> Result<Speech, String> + Send + Sync>;
/// Makes words of what was recorded.
pub type Hears = Arc<dyn Fn(&Recording) -> Result<String, String> + Send + Sync>;

/// What `tokens` of a spoken response cost at `per_million` dollars, in
/// millionths of a dollar.
pub fn speech_cost_micro_usd(tokens: u64, per_million: f64) -> u64 {
    (tokens as f64 * per_million).round() as u64
}

/// Speak `text` in `voice` with the configured speech model.  Billed.
pub fn synthesize(text: &str, voice: &str) -> Result<Speech, String> {
    let cfg = crate::config::get();
    let (provider, model) = crate::config::provider_for(cfg, &cfg.tts_model)
        .ok_or_else(|| format!("no provider for the speech model {}", cfg.tts_model))?;
    let key = crate::secrets::get(&provider.key_env)
        .ok_or_else(|| format!("{} is not set", provider.key_env))?;
    if !within_budget(cfg.budget_usd, session_spent_usd()) {
        return Err("the session's spending limit is reached".into());
    }
    let url = tts::realtime_url(&provider.base_url, model);
    let line = tts::sanitize_tts_text(text);
    let spoken = tts::realtime_speak(&url, &key, voice, &cfg.tts_instructions, &line)?;
    add_session_cost(speech_cost_micro_usd(spoken.tokens, cfg.tts_price));
    let rate = tts::REALTIME_RATE;
    Ok(Speech {
        samples: tts::pcm16_to_mono_f32(&spoken.pcm, 1, rate, rate),
        rate,
    })
}

/// Words from a clip with the configured transcription model.  Billed.
pub fn transcribe(recording: &Recording) -> Result<String, String> {
    crate::llm::stt::transcribe(recording)
}

/// Stand-ins for a session that may not call a provider.
pub fn no_provider() -> (Synth, Hears) {
    const WHY: &str = "speech needs a model provider, and this session runs without one";
    (
        Arc::new(|_, _| Err(WHY.into())),
        Arc::new(|_| Err(WHY.into())),
    )
}

/// Plays speech on a track through the engine.  A track's input is kept
/// between lines, so that what its effects still ring out is not cut off.
pub fn player(supervisor: Option<Supervisor>) -> Gives<Speech> {
    let inputs: Mutex<BTreeMap<TrackId, PcmInput>> = Mutex::default();
    Arc::new(move |track, speech, epoch| {
        let Some(supervisor) = &supervisor else {
            return Err("the app runs without an audio device, so nothing can be said".into());
        };
        // One line at a time: a second one waits for the first to be queued.
        let mut inputs = inputs.lock().unwrap_or_else(|e| e.into_inner());
        // A line for a project that went while it waited is not said.
        if epoch.is_some_and(|e| e != supervisor.epoch()) {
            return Err(crate::conductor::REPLACED.into());
        }
        let mut rest = speech.samples.as_slice();
        let (mut moved, mut reopened) = (Instant::now(), false);
        // An input kept from the project before is not this track's.
        if inputs.get(&track).is_some_and(PcmInput::retired) {
            inputs.remove(&track);
        }
        while !rest.is_empty() {
            let input = match inputs.entry(track) {
                Entry::Occupied(input) => input.into_mut(),
                Entry::Vacant(slot) => slot.insert(supervisor.pcm_input_in(epoch, track)?),
            };
            if input.retired() {
                // Another project was opened while this line played.
                inputs.remove(&track);
                return Err(crate::conductor::REPLACED.into());
            }
            let took = input.push(rest, speech.rate);
            rest = &rest[took..];
            if took > 0 {
                moved = Instant::now();
            } else if moved.elapsed() < STALLED {
                // The track's ring is full: it plays ten seconds behind us.
                std::thread::sleep(Duration::from_millis(20));
            } else if reopened {
                return Err(format!("{track} takes no sound"));
            } else {
                // The track was rebuilt since the last line: ask again.
                inputs.remove(&track);
                (moved, reopened) = (Instant::now(), true);
            }
        }
        Ok(())
    })
}
