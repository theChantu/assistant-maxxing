//! Speech to text through an OpenAI-compatible `/audio/transcriptions` endpoint, such as Groq's
//! or OpenAI's Whisper models.

use std::time::Duration;

use reqwest::{
    Client, Url,
    multipart::{Form, Part},
};
use serde::Deserialize;

use super::{
    catalog::Transcriber,
    gateway::{ModelError, read_body},
};

/// A voice note on its way to be transcribed. Held only for the length of the request.
pub(crate) struct Audio {
    pub(crate) file_name: String,
    pub(crate) media_type: String,
    pub(crate) data: Vec<u8>,
}

impl std::fmt::Debug for Audio {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Audio")
            .field("media_type", &self.media_type)
            .field("data", &"[REDACTED]")
            .field("size_bytes", &self.data.len())
            .finish()
    }
}

/// What the model heard. `segments` come with Whisper's `verbose_json` and carry its own
/// confidence measures; models that don't send them leave it empty.
#[derive(Clone, PartialEq, Deserialize)]
pub(crate) struct Transcription {
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) segments: Vec<Segment>,
}

impl std::fmt::Debug for Transcription {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Transcription")
            .field("text", &"[REDACTED]")
            .field("segments", &self.segments)
            .finish()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub(crate) struct Segment {
    pub(crate) avg_logprob: Option<f64>,
    pub(crate) no_speech_prob: Option<f64>,
    pub(crate) compression_ratio: Option<f64>,
}

/// Sends `audio` to `transcriber` and returns what it heard.
pub(super) async fn transcribe(
    client: &Client,
    transcriber: &Transcriber,
    api_key: Option<&str>,
    audio: Audio,
) -> Result<Transcription, ModelError> {
    let file = Part::bytes(audio.data)
        .file_name(audio.file_name)
        .mime_str(&audio.media_type)
        .map_err(ModelError::Request)?;
    let form = Form::new()
        .text("model", transcriber.model_id.clone())
        .text("response_format", "verbose_json")
        .part("file", file);
    let mut request = client
        .post(transcription_url(&transcriber.provider.base_url)?)
        .timeout(Duration::from_secs(120))
        .multipart(form);
    if let Some(api_key) = api_key {
        request = request.bearer_auth(api_key);
    }
    let response = request.send().await?;
    let status = response.status();
    if !status.is_success() {
        return Err(ModelError::Api {
            status,
            retry_after: None,
        });
    }
    serde_json::from_slice(&read_body(response).await?).map_err(ModelError::InvalidResponse)
}

fn transcription_url(base_url: &Url) -> Result<Url, ModelError> {
    let mut url = base_url.clone();
    url.path_segments_mut()
        .map_err(|_| ModelError::InvalidBaseUrl)?
        .pop_if_empty()
        .push("audio")
        .push("transcriptions");
    Ok(url)
}
