//! Voice notes and photos: which models may hear and see them, and turning them into the text of
//! a conversation turn. The audio and image bytes are never kept; the transcript or description
//! is, as the owner's message.

pub(crate) mod commands;
pub(crate) mod describe;
mod presentation;
pub(crate) mod transcribe;

use thiserror::Error;

use crate::model::gateway::ModelError;

/// Why a photo or voice note couldn't become a message.
#[derive(Debug, Error)]
pub(crate) enum MediaError {
    /// The owner hasn't chosen a model for this kind of media, so it goes nowhere.
    #[error("no model is chosen for this kind of media")]
    NotChosen,
    #[error("the model gave nothing back")]
    Empty,
    #[error(transparent)]
    Model(#[from] ModelError),
}

/// What the owner sees when a voice note can't be transcribed.
pub(crate) const VOICE_OFF: &str =
    "I can't listen to voice notes yet. Choose a transcription model with /media.";

/// What the owner sees when a photo can't be described.
pub(crate) const PHOTOS_OFF: &str =
    "I can't look at photos yet. Choose a model that can see them with /media.";
