//! Photos from Telegram: fetched only once the owner has chosen a model that may see them, then
//! handed to the companion as text. The bytes are dropped once the description is back.

use futures_util::StreamExt;
use teloxide::{
    net::Download,
    prelude::{Bot, Message, Requester},
    types::{FileMeta, PhotoSize, UserId},
};
use tracing::{info, warn};

use super::{TelegramError, active_user, run_command};
use crate::{
    application::ApplicationServices,
    command::Command,
    identity::User,
    media::{MediaError, PHOTOS_OFF, describe::photo_message},
    model::types::ImageContent,
};

/// Telegram's photos are a few hundred kilobytes; this leaves room and keeps requests small.
const MAX_PHOTO_BYTES: u32 = 5 * 1024 * 1024;

/// Telegram re-encodes every photo it delivers as JPEG.
const PHOTO_MEDIA_TYPE: &str = "image/jpeg";

const PHOTO_TOO_LARGE: &str =
    "That photo is too large for me to look at. Please send a smaller one.";
const PHOTO_FAILED: &str = "I couldn't look at that photo just now. Please try again.";

/// Handles a message that carries no text: a photo now, and voice notes later. Anything else is
/// ignored, as it always was.
pub(super) async fn receive(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    sender: UserId,
    bot_username: &str,
) -> Result<(), TelegramError> {
    let Some(sizes) = message.photo() else {
        return Ok(());
    };
    let Some(user) = active_user(bot, message, services, sender).await? else {
        return Ok(());
    };
    receive_photo(bot, message, services, &user, sizes, bot_username).await
}

async fn receive_photo(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    user: &User,
    sizes: &[PhotoSize],
    bot_username: &str,
) -> Result<(), TelegramError> {
    let chat = message.chat.id;
    let Some(photo) = photo_to_send(sizes) else {
        bot.send_message(chat, PHOTO_TOO_LARGE).await?;
        return Ok(());
    };
    // Nothing is fetched until a model may see it.
    let chosen = match services.media_models(user).await {
        Ok(models) => models.vision.is_some(),
        Err(error) => {
            warn!(user_id = user.id.as_i64(), error = %error, "could not read the owner's media models");
            false
        }
    };
    if !chosen {
        bot.send_message(chat, PHOTOS_OFF).await?;
        return Ok(());
    }
    let Some(data) = download(bot, &photo.file, MAX_PHOTO_BYTES).await? else {
        bot.send_message(chat, PHOTO_TOO_LARGE).await?;
        return Ok(());
    };
    info!(
        user_id = user.id.as_i64(),
        message_id = message.id.0,
        size_bytes = data.len(),
        has_caption = message.caption().is_some(),
        "received Telegram photo"
    );
    let image = ImageContent {
        media_type: PHOTO_MEDIA_TYPE.to_owned(),
        data,
    };
    let description = match services.describe_photo(user, image).await {
        Ok(description) => description,
        Err(MediaError::NotChosen) => {
            bot.send_message(chat, PHOTOS_OFF).await?;
            return Ok(());
        }
        Err(error) => {
            warn!(user_id = user.id.as_i64(), error = %error, "photo description failed");
            bot.send_message(chat, PHOTO_FAILED).await?;
            return Ok(());
        }
    };
    let content = photo_message(&description, message.caption());
    run_command(
        bot,
        message,
        services,
        user,
        Command::SubmitText { content },
        photo.file.unique_id.0.as_bytes(),
        bot_username,
    )
    .await
}

/// The sharpest size of a photo that is small enough to send on.
fn photo_to_send(sizes: &[PhotoSize]) -> Option<&PhotoSize> {
    sizes
        .iter()
        .filter(|size| size.file.size <= MAX_PHOTO_BYTES)
        .max_by_key(|size| u64::from(size.width) * u64::from(size.height))
}

/// Fetches a file into memory, or `None` once it grows past `limit` bytes.
async fn download(
    bot: &Bot,
    file: &FileMeta,
    limit: u32,
) -> Result<Option<Vec<u8>>, TelegramError> {
    let file = bot.get_file(file.id.clone()).await?;
    let mut stream = bot.download_file_stream(&file.path);
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| TelegramError::Download(Box::new(error)))?;
        if data.len() + chunk.len() > limit as usize {
            return Ok(None);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(Some(data))
}

#[cfg(test)]
mod tests {
    use teloxide::types::{FileId, FileUniqueId};

    use super::*;

    fn size(width: u32, bytes: u32) -> PhotoSize {
        PhotoSize {
            file: FileMeta {
                id: FileId(format!("file-{width}")),
                unique_id: FileUniqueId(format!("unique-{width}")),
                size: bytes,
            },
            width,
            height: width,
        }
    }

    #[test]
    fn sends_the_sharpest_photo_that_fits() {
        let sizes = [size(90, 2_000), size(800, 90_000), size(1280, 200_000)];
        assert_eq!(photo_to_send(&sizes).map(|size| size.width), Some(1280));

        let huge = [size(90, 2_000), size(4000, MAX_PHOTO_BYTES + 1)];
        assert_eq!(photo_to_send(&huge).map(|size| size.width), Some(90));

        assert!(photo_to_send(&[size(4000, MAX_PHOTO_BYTES + 1)]).is_none());
    }
}
