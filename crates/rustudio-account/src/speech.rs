//! Speech types for AudioTextToSpeech and AudioSpeechToText. Voice and
//! microphone audio are processed locally and between peers only; no
//! speech is sent to Roblox services in this build, so generation and
//! transcription report unavailable instead of making a request.

/// What the generated audio depends on.
#[derive(Clone, Debug, PartialEq)]
pub struct Speech {
    pub text: String,
    pub voice_id: i64,
    /// Semitones.
    pub pitch: f32,
    pub speed: f32,
    /// Translate the text into the player's language.
    pub auto_localize: bool,
}

/// Why a request gave nothing.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The service refused what was sent (its text, its voice, its audio).
    /// Sending the same again gives the same answer.
    Refused(String),
    /// Too many requests; the seconds the service asks to wait, if it says.
    Limited(Option<u64>),
    /// No answer, or a failure of the service.
    Unavailable(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(m) | Failure::Unavailable(m) => f.write_str(m),
            Failure::Limited(_) => f.write_str("Roblox is limiting requests"),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use requests::{generate, transcribe};

#[cfg(not(target_arch = "wasm32"))]
mod requests {
    use std::time::Duration;

    use super::{Failure, Speech};
    use crate::{Endpoints, Session};

    const LOCAL_ONLY: &str = "speech services are not sent to Roblox in this build; voice chat stays local between peers";

    pub fn generate(_session: &Session, _ep: &Endpoints, _speech: &Speech, _universe_id: i64, _timeout: Duration) -> Result<Vec<u8>, Failure> {
        Err(Failure::Unavailable(LOCAL_ONLY.into()))
    }

    pub fn transcribe(_session: &Session, _ep: &Endpoints, _clip: &[u8], _universe_id: i64, _timeout: Duration) -> Result<String, Failure> {
        Err(Failure::Unavailable(LOCAL_ONLY.into()))
    }
}
