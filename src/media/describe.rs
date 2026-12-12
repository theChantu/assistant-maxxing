//! Describing a photo, so the conversation can carry it as text.

use crate::model::types::{ContentPart, ImageContent, MessageRole, ModelMessage, ModelRequest};

/// Enough for a few sentences plus any text in the photo, and no more.
const MAX_DESCRIPTION_TOKENS: u32 = 300;

const INSTRUCTION: &str = "You describe a photo someone has just sent their personal companion, \
     so the companion can reply as if it had seen it. In two to four plain sentences, say what \
     the photo shows and anything that seems to matter to the sender. Quote any text you can read \
     in it exactly. Don't guess who people are. Reply with the description only.";

/// The request that asks the vision model to describe `image`.
pub(crate) fn request(image: ImageContent) -> ModelRequest {
    let mut request = ModelRequest::text(vec![
        ModelMessage::text(MessageRole::System, INSTRUCTION),
        ModelMessage {
            role: MessageRole::User,
            content: vec![ContentPart::Image(image)],
            tool_calls: Vec::new(),
            tool_call_id: None,
        },
    ]);
    request.max_output_tokens = Some(MAX_DESCRIPTION_TOKENS);
    request.temperature = Some(0.2);
    request
}

/// The model's reply as one line, or `None` when it said nothing.
pub(crate) fn description(reply: Option<&str>) -> Option<String> {
    let line = reply?.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then_some(line)
}

/// The owner's message for a photo: its description, then the caption they wrote with it.
pub(crate) fn photo_message(description: &str, caption: Option<&str>) -> String {
    match caption.map(str::trim).filter(|caption| !caption.is_empty()) {
        Some(caption) => format!("[Photo: {description}]\n{caption}"),
        None => format!("[Photo: {description}]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_holds_only_the_instruction_and_the_photo() {
        let image = ImageContent {
            media_type: "image/jpeg".to_owned(),
            data: vec![1, 2, 3],
        };

        let request = request(image.clone());

        assert_eq!(request.messages.len(), 2);
        assert_eq!(request.messages[1].content, vec![ContentPart::Image(image)]);
        assert!(request.tools.is_empty());
        assert_eq!(request.max_output_tokens, Some(MAX_DESCRIPTION_TOKENS));
    }

    #[test]
    fn a_description_is_one_line_and_never_blank() {
        assert_eq!(
            description(Some("  A dog\n\non a beach.  ")).as_deref(),
            Some("A dog on a beach.")
        );
        assert_eq!(description(Some(" \n ")), None);
        assert_eq!(description(None), None);
    }

    #[test]
    fn the_caption_follows_the_description() {
        assert_eq!(
            photo_message("A dog on a beach.", Some(" Look who I met! ")),
            "[Photo: A dog on a beach.]\nLook who I met!"
        );
        assert_eq!(
            photo_message("A dog on a beach.", Some("  ")),
            "[Photo: A dog on a beach.]"
        );
        assert_eq!(
            photo_message("A dog on a beach.", None),
            "[Photo: A dog on a beach.]"
        );
    }
}
