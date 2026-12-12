//! Voice notes and photos: which models may hear and see them, and turning them into the text of
//! a conversation turn. The audio and image bytes are never kept; the transcript or description
//! is, as the owner's message.

pub(crate) mod commands;
mod presentation;
