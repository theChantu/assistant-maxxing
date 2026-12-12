//! Photos and voice notes from Telegram. Each is fetched only once the owner has chosen a model
//! that may receive it, then handed to the companion as text. The bytes are dropped as soon as
//! the description or transcript is back.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use teloxide::{
    net::Download,
    payloads::SendMessageSetters,
    prelude::{Bot, Message, Requester},
    types::{
        ChatId, FileMeta, InlineKeyboardButton, InlineKeyboardMarkup, PhotoSize, UserId, Voice,
    },
};
use tracing::{info, warn};

use super::{Received, TelegramError, active_user, run_for, send_result};
use crate::{
    application::ApplicationServices,
    command::{Command, CommandOutcome, outcome::PlainDisplay},
    identity::{self, User},
    media::{MediaError, PHOTOS_OFF, VOICE_OFF, describe::photo_message, transcribe::Heard},
    model::{transcription::Audio, types::ImageContent},
};

/// Telegram's photos are a few hundred kilobytes; this leaves room and keeps requests small.
const MAX_PHOTO_BYTES: u32 = 5 * 1024 * 1024;

/// Telegram re-encodes every photo it delivers as JPEG.
const PHOTO_MEDIA_TYPE: &str = "image/jpeg";

const PHOTO_TOO_LARGE: &str =
    "That photo is too large for me to look at. Please send a smaller one.";
const PHOTO_FAILED: &str = "I couldn't look at that photo just now. Please try again.";

/// Five minutes of Telegram's Opus voice is well under a megabyte; the byte limit is a backstop.
const MAX_VOICE_SECONDS: u32 = 5 * 60;
const MAX_VOICE_BYTES: u32 = 10 * 1024 * 1024;

const VOICE_TOO_LONG: &str =
    "That voice note is too long for me. Please keep it under five minutes.";
const VOICE_FAILED: &str = "I couldn't listen to that voice note just now. Please try again.";
const VOICE_EXPIRED: &str = "That voice note expired. Please send it again.";
const VOICE_DROPPED: &str = "Okay, I've let that voice note go.";

/// How many voice notes may wait for a check at once, and for how long.
const MAX_HELD: usize = 20;
const HELD_FOR: Duration = Duration::from_secs(10 * 60);

/// Handles a message that carries no text: a photo or a voice note. Anything else is ignored, as
/// it always was.
pub(super) async fn receive(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    sender: UserId,
    pending: &PendingVoiceNotes,
    bot_username: &str,
) -> Result<(), TelegramError> {
    if message.photo().is_none() && message.voice().is_none() {
        return Ok(());
    }
    let Some(user) = active_user(bot, message, services, sender).await? else {
        return Ok(());
    };
    let incoming = Incoming {
        bot,
        services,
        user: &user,
        bot_username,
    };
    if let Some(sizes) = message.photo() {
        receive_photo(&incoming, message, sizes).await
    } else if let Some(voice) = message.voice() {
        receive_voice(&incoming, message, voice, pending).await
    } else {
        Ok(())
    }
}

async fn receive_photo(
    incoming: &Incoming<'_>,
    message: &Message,
    sizes: &[PhotoSize],
) -> Result<(), TelegramError> {
    let Incoming {
        bot,
        services,
        user,
        bot_username,
    } = *incoming;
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
    let received = Received::of(message);
    let (outcome, answered) = run_for(
        services,
        user,
        &received,
        Command::SubmitText { content },
        photo.file.unique_id.0.as_bytes(),
    )
    .await;
    send_result(bot, received.chat, outcome, bot_username, answered).await
}

/// What every step of handling an owner's voice note needs.
pub(super) struct Incoming<'a> {
    pub(super) bot: &'a Bot,
    pub(super) services: &'a ApplicationServices,
    pub(super) user: &'a User,
    pub(super) bot_username: &'a str,
}

async fn receive_voice(
    incoming: &Incoming<'_>,
    message: &Message,
    voice: &Voice,
    pending: &PendingVoiceNotes,
) -> Result<(), TelegramError> {
    let Incoming {
        bot,
        services,
        user,
        ..
    } = *incoming;
    let chat = message.chat.id;
    if voice.duration.seconds() > MAX_VOICE_SECONDS || voice.file.size > MAX_VOICE_BYTES {
        bot.send_message(chat, VOICE_TOO_LONG).await?;
        return Ok(());
    }
    // Nothing is fetched until a model may hear it.
    let chosen = match services.media_models(user).await {
        Ok(models) => models.transcription.is_some(),
        Err(error) => {
            warn!(user_id = user.id.as_i64(), error = %error, "could not read the owner's media models");
            false
        }
    };
    if !chosen {
        bot.send_message(chat, VOICE_OFF).await?;
        return Ok(());
    }
    let Some(data) = download(bot, &voice.file, MAX_VOICE_BYTES).await? else {
        bot.send_message(chat, VOICE_TOO_LONG).await?;
        return Ok(());
    };
    info!(
        user_id = user.id.as_i64(),
        message_id = message.id.0,
        size_bytes = data.len(),
        duration_seconds = voice.duration.seconds(),
        "received Telegram voice note"
    );
    let audio = Audio {
        file_name: "voice.ogg".to_owned(),
        media_type: voice
            .mime_type
            .as_ref()
            .map_or_else(|| "audio/ogg".to_owned(), ToString::to_string),
        data,
    };
    let heard = match services.transcribe_voice(user, audio).await {
        Ok(heard) => heard,
        Err(MediaError::NotChosen) => {
            bot.send_message(chat, VOICE_OFF).await?;
            return Ok(());
        }
        Err(error) => {
            warn!(user_id = user.id.as_i64(), error = %error, "voice note transcription failed");
            bot.send_message(chat, VOICE_FAILED).await?;
            return Ok(());
        }
    };
    let held = HeldVoiceNote {
        user: user.id,
        received: Received::of(message),
        unique_id: voice.file.unique_id.0.clone(),
        heard,
    };
    if !held.heard.uncertain {
        return act_on(incoming, held).await;
    }
    info!(
        user_id = user.id.as_i64(),
        "asked the owner to check a voice note"
    );
    let check = held.heard.check();
    if held.heard.text.is_empty() {
        bot.send_message(chat, check).await?;
        return Ok(());
    }
    let key = pending.hold(held, Instant::now());
    bot.send_message(chat, check)
        .reply_markup(check_buttons(&key))
        .await?;
    Ok(())
}

/// The owner's answer to "I might have misheard": go ahead with the voice note, or let it go.
pub(super) async fn answer_check(
    incoming: &Incoming<'_>,
    chat: ChatId,
    pending: &PendingVoiceNotes,
    key: &str,
    send: bool,
) -> Result<(), TelegramError> {
    let Some(held) = pending.take(key, incoming.user.id, Instant::now()) else {
        incoming.bot.send_message(chat, VOICE_EXPIRED).await?;
        return Ok(());
    };
    if send {
        act_on(incoming, held).await
    } else {
        incoming.bot.send_message(chat, VOICE_DROPPED).await?;
        Ok(())
    }
}

/// Runs the voice note as the owner's message, with what was heard above the reply and on any
/// approval it asks for.
async fn act_on(incoming: &Incoming<'_>, held: HeldVoiceNote) -> Result<(), TelegramError> {
    let line = held.heard.line();
    let (outcome, answered) = run_for(
        incoming.services,
        incoming.user,
        &held.received,
        Command::SubmitText {
            content: held.heard.message(),
        },
        held.unique_id.as_bytes(),
    )
    .await;
    let chat = held.received.chat;
    let outcome = match outcome {
        Ok(outcome) => Ok(with_heard(outcome, &line)),
        Err(failure) => {
            incoming.bot.send_message(chat, line).await?;
            Err(failure)
        }
    };
    send_result(incoming.bot, chat, outcome, incoming.bot_username, answered).await
}

/// Puts `line` above the reply and on every approval card, so the owner sees what was acted on.
fn with_heard(mut outcome: CommandOutcome, line: &str) -> CommandOutcome {
    prefix(&mut outcome.display, line);
    for approval in &mut outcome.approvals {
        prefix(&mut approval.display, line);
    }
    outcome
}

fn prefix(display: &mut PlainDisplay, line: &str) {
    match display.messages.first_mut() {
        Some(first) => *first = format!("{line}\n\n{first}"),
        None => display.messages.push(line.to_owned()),
    }
}

fn check_buttons(key: &str) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new([[
        InlineKeyboardButton::callback("Send it", format!("voice-send:{key}")),
        InlineKeyboardButton::callback("Discard", format!("voice-drop:{key}")),
    ]])
}

/// A voice note waiting for its owner to say it was heard right.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HeldVoiceNote {
    user: identity::UserId,
    received: Received,
    unique_id: String,
    heard: Heard,
}

/// Voice notes waiting for a check. They live only in memory: after a restart the owner is asked
/// to send the voice note again.
#[derive(Clone, Default)]
pub(super) struct PendingVoiceNotes(Arc<Mutex<VecDeque<(String, Instant, HeldVoiceNote)>>>);

impl PendingVoiceNotes {
    /// Holds a voice note and returns the key its buttons carry. The oldest goes once too many
    /// are waiting.
    fn hold(&self, held: HeldVoiceNote, now: Instant) -> String {
        let key = uuid::Uuid::new_v4().to_string();
        let mut notes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        notes.retain(|(_, at, _)| now.duration_since(*at) < HELD_FOR);
        while notes.len() >= MAX_HELD {
            notes.pop_front();
        }
        notes.push_back((key.clone(), now, held));
        key
    }

    /// Takes the owner's held voice note, if it is still waiting.
    fn take(&self, key: &str, user: identity::UserId, now: Instant) -> Option<HeldVoiceNote> {
        let mut notes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let index = notes
            .iter()
            .position(|(held_key, _, held)| held_key == key && held.user == user)?;
        let (_, at, held) = notes.remove(index)?;
        (now.duration_since(at) < HELD_FOR).then_some(held)
    }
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
    use chrono::{TimeZone, Utc};
    use teloxide::types::{FileId, FileUniqueId};

    use super::*;
    use crate::command::outcome::PresentedApproval;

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

    fn held(user: i64) -> HeldVoiceNote {
        HeldVoiceNote {
            user: identity::UserId::from_i64(user),
            received: Received {
                chat: ChatId(user),
                message_id: 7,
                date: Utc.with_ymd_and_hms(2025, 3, 1, 9, 0, 0).unwrap(),
            },
            unique_id: "voice-unique".to_owned(),
            heard: Heard {
                text: "call mum".to_owned(),
                uncertain: true,
            },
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

    #[test]
    fn an_approval_from_a_voice_note_starts_with_what_was_heard() {
        let outcome = CommandOutcome {
            display: PlainDisplay::one("I'll set that up once you approve."),
            approvals: vec![PresentedApproval {
                id: "approval".to_owned(),
                display: PlainDisplay::one("Create a reminder: call mum at 18:00"),
            }],
            ..CommandOutcome::default()
        };

        let outcome = with_heard(outcome, "🎙 Heard: “remind me to call mum at 6”");

        assert_eq!(
            outcome.approvals[0].display.messages[0],
            "🎙 Heard: “remind me to call mum at 6”\n\nCreate a reminder: call mum at 18:00"
        );
        assert!(outcome.display.messages[0].starts_with("🎙 Heard:"));
        let silent = with_heard(CommandOutcome::default(), "🎙 Heard: “hi”");
        assert_eq!(silent.display.messages, vec!["🎙 Heard: “hi”"]);
    }

    #[test]
    fn a_held_voice_note_is_taken_once_and_only_by_its_owner() {
        let pending = PendingVoiceNotes::default();
        let now = Instant::now();
        let key = pending.hold(held(1), now);

        assert_eq!(pending.take(&key, identity::UserId::from_i64(2), now), None);
        assert_eq!(
            pending.take(&key, identity::UserId::from_i64(1), now),
            Some(held(1))
        );
        assert_eq!(pending.take(&key, identity::UserId::from_i64(1), now), None);
    }

    #[test]
    fn held_voice_notes_expire_and_make_room() {
        let pending = PendingVoiceNotes::default();
        let start = Instant::now();
        let owner = identity::UserId::from_i64(1);
        let stale = pending.hold(held(1), start);
        assert_eq!(pending.take(&stale, owner, start + HELD_FOR), None);

        let first = pending.hold(held(1), start);
        let keys = (1..MAX_HELD)
            .map(|_| pending.hold(held(1), start))
            .collect::<Vec<_>>();
        let newest = pending.hold(held(1), start);

        assert_eq!(
            pending.take(&first, owner, start),
            None,
            "the oldest made room"
        );
        assert!(pending.take(&keys[0], owner, start).is_some());
        assert!(pending.take(&newest, owner, start).is_some());
    }
}
