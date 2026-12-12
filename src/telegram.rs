use teloxide::{
    ApiError, RequestError,
    dispatching::{UpdateFilterExt, UpdateHandler},
    dptree,
    error_handlers::LoggingErrorHandler,
    payloads::{EditMessageReplyMarkupSetters, SendMessageSetters, SetMyNameSetters},
    prelude::{Bot, Dispatcher, Message, Requester, Update},
    types::{CallbackQuery, ChatId, InlineKeyboardButton, InlineKeyboardMarkup, InputFile, UserId},
    update_listeners,
};
use thiserror::Error;
use tokio::sync::watch;
use tracing::{error, info, warn};

mod media;

use crate::{
    application::ApplicationServices,
    command::{
        Command, CommandContext, CommandOutcome, ParsedInput, execute,
        outcome::{CommandError, PlainDisplay, PresentedApproval},
        parse,
    },
    conversation::{ApprovalDecision, InvocationOrigin, commands::ConversationCommand},
    delivery::{
        DeliveryAdapter, DeliveryEnvelope, DeliveryFailure, DeliveryFailureKind,
        DeliveryInteraction,
    },
    identity::{IdentityError, User},
    transport::{DeliveryTarget, ExternalId, OperationId, Principal, SourceEvent, Transport},
};

const TELEGRAM_MESSAGE_LIMIT: usize = 4096;
const ACCESS_REQUIRED_MESSAGE: &str = "This assistant is invitation-only.";
const INVALID_INVITE_MESSAGE: &str = "That invitation is invalid or expired.";
/// How often the bot's display name is checked against the owner's companion name.
const BOT_NAME_SYNC_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) struct TelegramBot {
    bot: Bot,
    services: ApplicationServices,
    default_timezone: chrono_tz::Tz,
    /// The owner whose companion name the bot displays. Everyone who talks to the bot sees the
    /// same name, so only one owner's name can drive it.
    name_owner: Option<User>,
}

impl TelegramBot {
    pub(crate) fn new(
        bot_token: String,
        services: ApplicationServices,
        default_timezone: chrono_tz::Tz,
    ) -> Self {
        Self {
            bot: Bot::new(bot_token),
            services,
            default_timezone,
            name_owner: None,
        }
    }

    /// Shows `owner`'s companion name as the bot's name.
    pub(crate) fn with_name_owner(mut self, owner: User) -> Self {
        self.name_owner = Some(owner);
        self
    }

    pub(crate) fn client(&self) -> Bot {
        self.bot.clone()
    }

    pub(crate) async fn run(
        self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), TelegramError> {
        let bot = self.bot;
        let bot_info = tokio::select! {
            result = bot.get_me() => result?,
            () = shutdown_requested(&mut shutdown) => return Ok(()),
        };
        let bot_username = bot_info.username().to_owned();
        info!(bot_username, "connected to Telegram");
        if let Some(owner) = self.name_owner {
            tokio::spawn(sync_bot_name(
                bot.clone(),
                self.services.clone(),
                owner,
                shutdown.clone(),
            ));
        }

        let mut dispatcher = Dispatcher::builder(bot.clone(), message_handler())
            .dependencies(dptree::deps![
                self.services,
                self.default_timezone,
                bot_username,
                media::PendingVoiceNotes::default()
            ])
            .error_handler(LoggingErrorHandler::with_custom_text(
                "Telegram update handler failed",
            ))
            .build();
        let shutdown_token = dispatcher.shutdown_token();
        let listener = tokio::select! {
            listener = update_listeners::polling_default(bot) => listener,
            () = shutdown_requested(&mut shutdown) => return Ok(()),
        };
        let dispatch = dispatcher.try_dispatch_with_listener(
            listener,
            LoggingErrorHandler::with_custom_text("Telegram update listener failed"),
        );
        tokio::pin!(dispatch);

        tokio::select! {
            result = &mut dispatch => result?,
            () = shutdown_requested(&mut shutdown) => {
                if shutdown_token.shutdown().is_ok() {
                    dispatch.await?;
                }
            }
        }
        Ok(())
    }
}

/// Keeps the bot's display name equal to the owner's companion name. An unnamed companion
/// clears the dedicated name, so Telegram shows the name set in BotFather.
async fn sync_bot_name(
    bot: Bot,
    services: ApplicationServices,
    owner: User,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut sync = BotNameSync::default();
    loop {
        match services.companion_self(&owner).await {
            Ok(current) => {
                if let Some(name) = sync.pending(current.fields.name) {
                    match bot
                        .set_my_name()
                        .name(name.clone().unwrap_or_default())
                        .await
                    {
                        Ok(_) => {
                            info!("updated the Telegram bot name");
                            sync.applied(name);
                        }
                        Err(error) => {
                            warn!(error = %error, "could not update the Telegram bot name")
                        }
                    }
                }
            }
            Err(error) => warn!(error = %error, "could not read the companion name for Telegram"),
        }
        tokio::select! {
            () = tokio::time::sleep(BOT_NAME_SYNC_INTERVAL) => {}
            () = shutdown_requested(&mut shutdown) => return,
        }
    }
}

/// Remembers the last name Telegram accepted, so the bot is only renamed after a change.
#[derive(Default)]
struct BotNameSync {
    applied: Option<Option<String>>,
}

impl BotNameSync {
    /// The name to send, if it differs from the last one applied. `Some(None)` clears it.
    fn pending(&self, current: Option<String>) -> Option<Option<String>> {
        (self.applied.as_ref() != Some(&current)).then_some(current)
    }

    fn applied(&mut self, name: Option<String>) {
        self.applied = Some(name);
    }
}

async fn shutdown_requested(shutdown: &mut watch::Receiver<bool>) {
    if !*shutdown.borrow() {
        let _ = shutdown.changed().await;
    }
}

fn message_handler() -> UpdateHandler<TelegramError> {
    dptree::entry()
        .branch(Update::filter_message().endpoint(receive_message))
        .branch(Update::filter_callback_query().endpoint(receive_callback))
}

fn reject_non_private_message(message: &Message) -> bool {
    if !message.chat.is_private() {
        warn!(
            chat_id = message.chat.id.0,
            telegram_user_id = ?message.from.as_ref().map(|user| user.id.0),
            message_id = message.id.0,
            "ignored non-private Telegram message"
        );
        return true;
    }
    false
}

async fn receive_message(
    bot: Bot,
    message: Message,
    services: ApplicationServices,
    default_timezone: chrono_tz::Tz,
    bot_username: String,
    pending: media::PendingVoiceNotes,
) -> Result<(), TelegramError> {
    if reject_non_private_message(&message) {
        return Ok(());
    }
    let Some(sender) = message.from.as_ref() else {
        warn!(
            chat_id = message.chat.id.0,
            message_id = message.id.0,
            "ignored Telegram message without sender"
        );
        return Ok(());
    };
    if message.chat.id.0 != sender.id.0 as i64 {
        warn!(
            chat_id = message.chat.id.0,
            telegram_user_id = sender.id.0,
            message_id = message.id.0,
            "ignored private Telegram message with mismatched sender and chat"
        );
        return Ok(());
    }
    let Some(text) = message.text() else {
        return media::receive(
            &bot,
            &message,
            &services,
            sender.id,
            &pending,
            &bot_username,
        )
        .await;
    };
    if command_targets_other_bot(text, &bot_username) {
        return Ok(());
    }

    if let Some(token) = parse_start_token(text)
        && !token.is_empty()
    {
        return redeem_invite(
            &bot,
            &message,
            &services,
            sender.id,
            token,
            default_timezone,
        )
        .await;
    }

    let Some(user) = active_user(&bot, &message, &services, sender.id).await? else {
        return Ok(());
    };
    if parse_start_token(text).is_some() {
        bot.send_message(message.chat.id, "Your account is already active.")
            .await?;
        return Ok(());
    }

    let adapter_text = strip_matching_command_target(text, &bot_username);
    let command = match parse(adapter_text.as_deref().unwrap_or(text)) {
        ParsedInput::Command(command) => command,
        ParsedInput::Text(command) => {
            info!(
                user_id = user.id.as_i64(),
                chat_id = message.chat.id.0,
                telegram_user_id = sender.id.0,
                message_id = message.id.0,
                text_length = text.chars().count(),
                "received Telegram text message"
            );
            command
        }
        ParsedInput::UnknownCommand => {
            bot.send_message(message.chat.id, "Unknown command.")
                .await?;
            return Ok(());
        }
    };
    let received = Received::of(&message);
    let (outcome, answered) = run_for(&services, &user, &received, command, text.as_bytes()).await;
    send_result(&bot, received.chat, outcome, &bot_username, answered).await
}

/// Where and when one of the owner's messages arrived: what a command run for it answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Received {
    chat: ChatId,
    message_id: i32,
    date: chrono::DateTime<chrono::Utc>,
}

impl Received {
    fn of(message: &Message) -> Self {
        Self {
            chat: message.chat.id,
            message_id: message.id.0,
            date: message.date,
        }
    }
}

/// The registered, active owner who sent `message`. Anyone else is told they need access.
async fn active_user(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    sender: UserId,
) -> Result<Option<User>, TelegramError> {
    let principal = telegram_principal(sender);
    let Some(user) = services.resolve_principal(&principal).await? else {
        warn!(
            chat_id = message.chat.id.0,
            telegram_user_id = sender.0,
            message_id = message.id.0,
            "ignored unregistered Telegram user"
        );
        bot.send_message(message.chat.id, ACCESS_REQUIRED_MESSAGE)
            .await?;
        return Ok(None);
    };
    if !user.is_active() {
        warn!(
            user_id = user.id.as_i64(),
            telegram_user_id = sender.0,
            message_id = message.id.0,
            "ignored disabled Telegram user"
        );
        bot.send_message(message.chat.id, ACCESS_REQUIRED_MESSAGE)
            .await?;
        return Ok(None);
    }
    Ok(Some(user))
}

/// Runs a command for one of the owner's messages. `payload` identifies what the message
/// carried, so a redelivered message is answered once. Returns the result and, for a chat turn,
/// the id of the message it answered.
async fn run_for(
    services: &ApplicationServices,
    user: &User,
    received: &Received,
    command: Command,
    payload: &[u8],
) -> (Result<CommandOutcome, CommandError>, Option<String>) {
    let context = telegram_context(
        user,
        received.chat,
        received.message_id.to_string(),
        payload,
        "command",
        received.date,
        i64::from(received.message_id),
    );
    let chat_source =
        matches!(command, Command::SubmitText { .. }).then(|| context.origin.source.clone());
    let outcome = execute(services, command, context).await;
    // Offer actions on the message the assistant answered, whether or not the turn succeeded.
    let answered = match chat_source {
        Some(source) => services
            .inbound_message_id(user, &source)
            .await
            .ok()
            .flatten(),
        None => None,
    };
    (outcome, answered)
}

async fn receive_callback(
    bot: Bot,
    query: CallbackQuery,
    services: ApplicationServices,
    bot_username: String,
    pending: media::PendingVoiceNotes,
) -> Result<(), TelegramError> {
    bot.answer_callback_query(query.id.clone()).await?;
    let Some(callback) = query.data.as_deref().and_then(parse_callback) else {
        return Ok(());
    };
    let Some(message) = query.message.as_ref() else {
        return Ok(());
    };
    let chat = message.chat();
    if !chat.is_private() || chat.id.0 != query.from.id.0 as i64 {
        return Ok(());
    }
    let principal = telegram_principal(query.from.id);
    let Some(user) = services.resolve_principal(&principal).await? else {
        return Ok(());
    };
    if !user.is_active() {
        return Ok(());
    }
    let (command, answered) = match callback {
        Callback::Run(command) => (command, None),
        Callback::ShowMessageActions { message_id, failed } => {
            bot.edit_message_reply_markup(chat.id, message.id())
                .reply_markup(message_actions(&message_id, failed))
                .await?;
            return Ok(());
        }
        Callback::VoiceNote { key, send } => {
            // Take the buttons off so the voice note can't be sent twice.
            bot.edit_message_reply_markup(chat.id, message.id()).await?;
            let incoming = media::Incoming {
                bot: &bot,
                services: &services,
                user: &user,
                bot_username: &bot_username,
            };
            return media::answer_check(&incoming, chat.id, &pending, &key, send).await;
        }
        Callback::Rewind(command, id) => {
            // Take the buttons off so the same message can't be retried or reverted twice.
            bot.edit_message_reply_markup(chat.id, message.id()).await?;
            let retrying = matches!(
                command,
                Command::Conversation(ConversationCommand::Retry { .. })
            );
            (command, retrying.then_some(id))
        }
    };
    let payload = query.data.as_deref().unwrap_or_default();
    let context = telegram_context(
        &user,
        chat.id,
        query.id.to_string(),
        payload.as_bytes(),
        "callback",
        chrono::Utc::now(),
        -1,
    );
    let outcome = execute(&services, command, context).await;
    send_result(&bot, chat.id, outcome, &bot_username, answered).await
}

fn telegram_context<'a>(
    user: &'a User,
    chat_id: ChatId,
    operation_id: String,
    payload: &[u8],
    approval_method: &str,
    occurred_at: chrono::DateTime<chrono::Utc>,
    event_sequence: i64,
) -> CommandContext<'a> {
    let transport = Transport::telegram();
    CommandContext {
        user,
        origin: InvocationOrigin {
            source: SourceEvent::new(
                transport.clone(),
                ExternalId::new(chat_id.0.to_string()).expect("Telegram chat ID is valid"),
                OperationId::new(operation_id).expect("Telegram operation ID is valid"),
                payload,
            ),
            delivery_target: DeliveryTarget::new(
                transport,
                ExternalId::new(chat_id.0.to_string()).expect("Telegram chat ID is valid"),
            ),
            timezone: user.timezone,
        },
        approval_method: ExternalId::new(approval_method)
            .expect("Telegram approval method is valid"),
        occurred_at,
        event_sequence,
        now: chrono::Utc::now(),
    }
}

/// Sends a command's result. When it answered one of the owner's messages, the last message
/// sent carries the "⋯" button for it.
async fn send_result(
    bot: &Bot,
    chat_id: ChatId,
    result: Result<CommandOutcome, CommandError>,
    bot_username: &str,
    answered: Option<String>,
) -> Result<(), TelegramError> {
    let actions = answered.map(|id| message_menu(&id, result.is_err()));
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(failure) => {
            error!(
                error_code = failure.code().as_str(),
                error_class = ?failure.class(),
                "command execution failed"
            );
            let request = bot.send_message(chat_id, failure.safe_message());
            match actions {
                Some(actions) => request.reply_markup(actions).await?,
                None => request.await?,
            };
            return Ok(());
        }
    };
    send_outcome(bot, chat_id, outcome, bot_username, actions).await
}

async fn send_outcome(
    bot: &Bot,
    chat_id: ChatId,
    outcome: CommandOutcome,
    bot_username: &str,
    actions: Option<InlineKeyboardMarkup>,
) -> Result<(), TelegramError> {
    send_display(bot, chat_id, outcome.display, bot_username, actions).await?;
    for approval in outcome.approvals {
        send_approval(bot, chat_id, approval).await?;
    }
    if let Some(artifact) = outcome.artifact {
        bot.send_document(
            chat_id,
            InputFile::memory(artifact.bytes).file_name(artifact.file_name),
        )
        .await?;
    }
    Ok(())
}

async fn send_display(
    bot: &Bot,
    chat_id: ChatId,
    display: PlainDisplay,
    bot_username: &str,
    mut actions: Option<InlineKeyboardMarkup>,
) -> Result<(), TelegramError> {
    let messages = render_telegram_display(display, bot_username);
    let chunks: Vec<&str> = messages
        .iter()
        .flat_map(|message| split_message(message, TELEGRAM_MESSAGE_LIMIT))
        .collect();
    let last = chunks.len().saturating_sub(1);
    for (index, chunk) in chunks.into_iter().enumerate() {
        let request = bot.send_message(chat_id, chunk);
        match actions.take().filter(|_| index == last) {
            Some(actions) => request.reply_markup(actions).await?,
            None => request.await?,
        };
    }
    Ok(())
}

/// The single "⋯" button on a message the assistant answered; tapping it shows the actions.
fn message_menu(message_id: &str, failed: bool) -> InlineKeyboardMarkup {
    let action = if failed { "failed" } else { "msg" };
    InlineKeyboardMarkup::new([[InlineKeyboardButton::callback(
        "⋯",
        format!("{action}:{message_id}"),
    )]])
}

/// Revert, and Retry when the turn failed.
fn message_actions(message_id: &str, failed: bool) -> InlineKeyboardMarkup {
    let mut row = Vec::new();
    if failed {
        row.push(InlineKeyboardButton::callback(
            "Retry",
            format!("retry:{message_id}"),
        ));
    }
    row.push(InlineKeyboardButton::callback(
        "Revert",
        format!("revert:{message_id}"),
    ));
    InlineKeyboardMarkup::new([row])
}

fn render_telegram_display(display: PlainDisplay, bot_username: &str) -> Vec<String> {
    let mut messages = display.messages;
    let mut append = |value: String| {
        if let Some(message) = messages.last_mut() {
            message.push('\n');
            message.push_str(&value);
        } else {
            messages.push(value);
        }
    };
    if let Some(link) = display.onboarding_link {
        append(format!("https://t.me/{bot_username}?start={}", link.token));
    }
    if let Some(api_token) = display.api_token {
        append(format!("API token: {}", api_token.token.expose()));
    }
    messages
}

async fn send_approval(
    bot: &Bot,
    chat_id: ChatId,
    approval: PresentedApproval,
) -> Result<(), TelegramError> {
    let keyboard = InlineKeyboardMarkup::new([[
        InlineKeyboardButton::callback("Approve", format!("approve:{}", approval.id)),
        InlineKeyboardButton::callback("Reject", format!("reject:{}", approval.id)),
    ]]);
    let text = approval.display.render();
    let chunks = split_message(&text, TELEGRAM_MESSAGE_LIMIT);
    let chunk_count = chunks.len();
    for (index, chunk) in chunks.into_iter().enumerate() {
        let request = bot.send_message(chat_id, chunk);
        if index + 1 == chunk_count {
            request.reply_markup(keyboard.clone()).await?;
        } else {
            request.await?;
        }
    }
    Ok(())
}

/// What tapping an inline button asks for.
#[derive(Debug, PartialEq, Eq)]
enum Callback {
    Run(Command),
    /// Swap a message's "⋯" button for its actions; Retry only after a failed turn.
    ShowMessageActions {
        message_id: String,
        failed: bool,
    },
    /// Retry or revert a message, then take its buttons off.
    Rewind(Command, String),
    /// Go ahead with a voice note held for checking, or let it go.
    VoiceNote {
        key: String,
        send: bool,
    },
}

fn parse_callback(value: &str) -> Option<Callback> {
    let (action, id) = value.split_once(':')?;
    if uuid::Uuid::parse_str(id).is_err() {
        return None;
    }
    let message_id = id.to_owned();
    match action {
        "msg" | "failed" => Some(Callback::ShowMessageActions {
            message_id,
            failed: action == "failed",
        }),
        "retry" => Some(Callback::Rewind(
            Command::Conversation(ConversationCommand::Retry {
                message_id: Some(message_id.clone()),
            }),
            message_id,
        )),
        "voice-send" | "voice-drop" => Some(Callback::VoiceNote {
            key: message_id,
            send: action == "voice-send",
        }),
        "revert" => Some(Callback::Rewind(
            Command::Conversation(ConversationCommand::Revert {
                message_id: message_id.clone(),
            }),
            message_id,
        )),
        _ => parse_approval_callback(action, id).map(Callback::Run),
    }
}

fn parse_approval_callback(action: &str, approval_id: &str) -> Option<Command> {
    match action {
        "approve" => Some(Command::Approval(
            crate::command::approval::ApprovalCommand::Decide {
                approval_id: Some(approval_id.to_owned()),
                decision: ApprovalDecision::Approve,
            },
        )),
        "reject" => Some(Command::Approval(
            crate::command::approval::ApprovalCommand::Decide {
                approval_id: Some(approval_id.to_owned()),
                decision: ApprovalDecision::Reject,
            },
        )),
        "routine_approve" => Some(Command::Routine(
            crate::automation::routine_commands::RoutineCommand::DecideAction {
                id: Some(approval_id.to_owned()),
                approve: true,
            },
        )),
        "routine_reject" => Some(Command::Routine(
            crate::automation::routine_commands::RoutineCommand::DecideAction {
                id: Some(approval_id.to_owned()),
                approve: false,
            },
        )),
        _ => None,
    }
}

fn parse_start_token(text: &str) -> Option<&str> {
    let text = text.trim();
    let split_at = text.find(char::is_whitespace).unwrap_or(text.len());
    let command = text[..split_at].split('@').next()?;
    (command == "/start").then(|| {
        text[split_at..]
            .split_whitespace()
            .next()
            .unwrap_or_default()
    })
}

async fn redeem_invite(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    telegram_id: UserId,
    token: &str,
    default_timezone: chrono_tz::Tz,
) -> Result<(), TelegramError> {
    match services
        .redeem_invite(
            &telegram_principal(telegram_id),
            token,
            default_timezone,
            chrono::Utc::now(),
        )
        .await
    {
        Ok(user) => {
            info!(
                user_id = user.id.as_i64(),
                telegram_user_id = telegram_id.0,
                "Telegram user accepted invitation"
            );
            bot.send_message(message.chat.id, "Welcome. Your account is now active.")
                .await?;
        }
        Err(IdentityError::InvalidInvite) => {
            bot.send_message(message.chat.id, INVALID_INVITE_MESSAGE)
                .await?;
        }
        Err(IdentityError::AlreadyRegistered) => {
            bot.send_message(message.chat.id, "Your account is already registered.")
                .await?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn command_targets_other_bot(text: &str, bot_username: &str) -> bool {
    text.split_whitespace()
        .next()
        .filter(|command| command.starts_with('/'))
        .and_then(|command| command.split_once('@'))
        .is_some_and(|(_, target)| !target.eq_ignore_ascii_case(bot_username))
}

fn strip_matching_command_target(text: &str, bot_username: &str) -> Option<String> {
    let trimmed = text.trim_start();
    let split_at = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let command = &trimmed[..split_at];
    let (name, target) = command.split_once('@')?;
    if !name.starts_with('/') || !target.eq_ignore_ascii_case(bot_username) {
        return None;
    }
    Some(format!("{name}{}", &trimmed[split_at..]))
}

fn split_message(message: &str, max_chars: usize) -> Vec<&str> {
    assert!(max_chars > 0, "message chunk size must be positive");
    let mut chunks = Vec::new();
    let mut remaining = message;
    while !remaining.is_empty() {
        let mut hard_split = None;
        let mut preferred_split = None;
        for (char_index, (byte_index, character)) in remaining.char_indices().enumerate() {
            if char_index == max_chars {
                hard_split = Some(byte_index);
                break;
            }
            if character.is_whitespace() && char_index + 1 >= max_chars / 2 {
                preferred_split = Some(byte_index + character.len_utf8());
            }
        }
        let Some(hard_split) = hard_split else {
            chunks.push(remaining);
            break;
        };
        let split_at = preferred_split.unwrap_or(hard_split);
        chunks.push(&remaining[..split_at]);
        remaining = &remaining[split_at..];
    }
    chunks
}

fn telegram_principal(user_id: UserId) -> Principal {
    Principal::new(
        Transport::telegram(),
        ExternalId::new(user_id.0.to_string()).expect("Telegram user ID is valid"),
    )
}

impl DeliveryAdapter for Bot {
    async fn send(&self, delivery: DeliveryEnvelope<'_>) -> Result<(), DeliveryFailure> {
        let target = delivery.target;
        if target.transport != Transport::telegram() {
            return Err(DeliveryFailure::new(
                DeliveryFailureKind::UnsupportedTransport,
            ));
        }
        let chat_id = target
            .address
            .as_str()
            .parse::<i64>()
            .map_err(|_| DeliveryFailure::new(DeliveryFailureKind::AddressChanged))?;
        let keyboard = delivery_keyboard(delivery.interaction);
        let chunks = split_message(delivery.content, TELEGRAM_MESSAGE_LIMIT);
        let chunk_count = chunks.len();
        for (index, chunk) in chunks.into_iter().enumerate() {
            let request = self.send_message(ChatId(chat_id), chunk);
            let result = if index + 1 == chunk_count {
                if let Some(keyboard) = keyboard.clone() {
                    request.reply_markup(keyboard).await
                } else {
                    request.await
                }
            } else {
                request.await
            };
            result.map_err(telegram_delivery_failure)?;
        }
        Ok(())
    }
}

fn delivery_keyboard(interaction: Option<DeliveryInteraction<'_>>) -> Option<InlineKeyboardMarkup> {
    let DeliveryInteraction::RoutineActionDecision { action_ids } = interaction?;
    let multiple = action_ids.len() > 1;
    let rows = action_ids.iter().enumerate().map(|(index, action_id)| {
        let suffix = if multiple {
            format!(" {}", index + 1)
        } else {
            String::new()
        };
        [
            InlineKeyboardButton::callback(
                format!("Approve{suffix}"),
                format!("routine_approve:{action_id}"),
            ),
            InlineKeyboardButton::callback(
                format!("Reject{suffix}"),
                format!("routine_reject:{action_id}"),
            ),
        ]
    });
    Some(InlineKeyboardMarkup::new(rows))
}

fn telegram_delivery_failure(error: RequestError) -> DeliveryFailure {
    match error {
        RequestError::RetryAfter(seconds) => {
            DeliveryFailure::retry_after(DeliveryFailureKind::RateLimited, seconds.duration())
        }
        RequestError::Network(error) if error.is_timeout() => {
            DeliveryFailure::new(DeliveryFailureKind::Timeout)
        }
        RequestError::Network(_) => DeliveryFailure::new(DeliveryFailureKind::Network),
        RequestError::Api(ApiError::Unknown(_)) => {
            DeliveryFailure::new(DeliveryFailureKind::Provider)
        }
        RequestError::Api(_) => DeliveryFailure::new(DeliveryFailureKind::Rejected),
        RequestError::MigrateToChatId(_) => {
            DeliveryFailure::new(DeliveryFailureKind::AddressChanged)
        }
        RequestError::InvalidJson { .. } => {
            DeliveryFailure::new(DeliveryFailureKind::InvalidResponse)
        }
        RequestError::Io(_) => DeliveryFailure::new(DeliveryFailureKind::Io),
    }
}

#[derive(Debug, Error)]
pub(crate) enum TelegramError {
    #[error("Telegram request failed")]
    Request(#[from] teloxide::RequestError),

    #[error("Telegram file download failed")]
    Download(#[source] Box<dyn std::error::Error + Send + Sync>),

    #[error(transparent)]
    Identity(#[from] IdentityError),
}

#[cfg(test)]
mod tests {
    use teloxide::{ApiError, RequestError};

    #[test]
    fn the_bot_is_renamed_only_after_the_companion_name_changes() {
        let mut sync = super::BotNameSync::default();
        assert_eq!(
            sync.pending(None),
            Some(None),
            "the first check always applies"
        );
        sync.applied(None);
        assert_eq!(sync.pending(None), None);
        assert_eq!(sync.pending(Some("Juno".into())), Some(Some("Juno".into())));
        sync.applied(Some("Juno".into()));
        assert_eq!(sync.pending(Some("Juno".into())), None);
        assert_eq!(sync.pending(None), Some(None));
    }

    use crate::{
        api_token::ApiTokenSecret,
        command::{
            Command, ParsedInput,
            outcome::{OnboardingLink, PlainDisplay, PresentedApiToken},
            parse,
        },
        conversation::ApprovalDecision,
        delivery::{DeliveryFailureKind, DeliveryInteraction},
    };

    use super::{
        Callback, ConversationCommand, command_targets_other_bot, delivery_keyboard,
        message_actions, message_menu, parse_callback, parse_start_token, render_telegram_display,
        split_message, strip_matching_command_target, telegram_delivery_failure,
    };

    #[test]
    fn keeps_start_onboarding_in_the_telegram_adapter() {
        assert_eq!(parse_start_token("/start abc123"), Some("abc123"));
        assert_eq!(parse_start_token("/start@assistant_bot"), Some(""));
        assert_eq!(parse_start_token("/new"), None);
    }

    #[test]
    fn callback_builds_the_neutral_approval_command() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            parse_callback(&format!("approve:{id}")),
            Some(Callback::Run(Command::Approval(
                crate::command::approval::ApprovalCommand::Decide {
                    approval_id: Some(id.into()),
                    decision: ApprovalDecision::Approve,
                }
            )))
        );
        assert_eq!(parse_callback("approve:not-a-uuid"), None);
        assert_eq!(
            parse_callback(&format!("routine_approve:{id}")),
            Some(Callback::Run(Command::Routine(
                crate::automation::routine_commands::RoutineCommand::DecideAction {
                    id: Some(id.into()),
                    approve: true,
                }
            )))
        );
        assert_eq!(
            parse_callback(&format!("routine_reject:{id}")),
            Some(Callback::Run(Command::Routine(
                crate::automation::routine_commands::RoutineCommand::DecideAction {
                    id: Some(id.into()),
                    approve: false,
                }
            )))
        );
    }

    #[test]
    fn message_callbacks_reveal_then_retry_or_revert_the_message() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(
            parse_callback(&format!("msg:{id}")),
            Some(Callback::ShowMessageActions {
                message_id: id.into(),
                failed: false,
            })
        );
        assert_eq!(
            parse_callback(&format!("failed:{id}")),
            Some(Callback::ShowMessageActions {
                message_id: id.into(),
                failed: true,
            })
        );
        assert_eq!(
            parse_callback(&format!("retry:{id}")),
            Some(Callback::Rewind(
                Command::Conversation(ConversationCommand::Retry {
                    message_id: Some(id.into()),
                }),
                id.into(),
            ))
        );
        assert_eq!(
            parse_callback(&format!("revert:{id}")),
            Some(Callback::Rewind(
                Command::Conversation(ConversationCommand::Revert {
                    message_id: id.into(),
                }),
                id.into(),
            ))
        );
        assert_eq!(parse_callback("retry:not-a-uuid"), None);
        let key = "8f0c3b0e-3c55-4a4e-9a55-3b8f6f7d2f10";
        assert_eq!(
            parse_callback(&format!("voice-send:{key}")),
            Some(Callback::VoiceNote {
                key: key.to_owned(),
                send: true,
            })
        );
        assert_eq!(
            parse_callback(&format!("voice-drop:{key}")),
            Some(Callback::VoiceNote {
                key: key.to_owned(),
                send: false,
            })
        );
        assert_eq!(parse_callback("voice-send:not-a-uuid"), None);
        let labels = |failed| {
            let value = serde_json::to_value(message_actions(id, failed)).unwrap();
            value["inline_keyboard"][0]
                .as_array()
                .unwrap()
                .iter()
                .map(|button| {
                    assert!(button["callback_data"].as_str().unwrap().len() <= 64);
                    button["text"].as_str().unwrap().to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(true), ["Retry", "Revert"]);
        assert_eq!(
            labels(false),
            ["Revert"],
            "an answered message can't be retried"
        );
        let menu = serde_json::to_value(message_menu(id, true)).unwrap();
        assert!(
            menu["inline_keyboard"][0][0]["callback_data"]
                .as_str()
                .unwrap()
                .len()
                <= 64
        );
    }

    #[test]
    fn routine_delivery_keyboard_uses_bounded_action_callbacks() {
        let action_ids = [
            uuid::Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap(),
            uuid::Uuid::parse_str("550e8400-e29b-41d4-a716-446655440001").unwrap(),
        ];
        let keyboard = delivery_keyboard(Some(DeliveryInteraction::RoutineActionDecision {
            action_ids: &action_ids,
        }))
        .unwrap();
        let value = serde_json::to_value(keyboard).unwrap();
        assert_eq!(value["inline_keyboard"].as_array().unwrap().len(), 2);
        assert_eq!(value["inline_keyboard"][0][0]["text"], "Approve 1");
        assert_eq!(
            value["inline_keyboard"][0][0]["callback_data"],
            "routine_approve:550e8400-e29b-41d4-a716-446655440000"
        );
        assert_eq!(value["inline_keyboard"][1][1]["text"], "Reject 2");
        assert_eq!(
            value["inline_keyboard"][1][1]["callback_data"],
            "routine_reject:550e8400-e29b-41d4-a716-446655440001"
        );
    }

    #[test]
    fn retries_unknown_telegram_api_errors_but_rejects_known_permanent_errors() {
        assert_eq!(
            telegram_delivery_failure(RequestError::Api(ApiError::Unknown("server error".into())))
                .kind(),
            DeliveryFailureKind::Provider
        );
        assert_eq!(
            telegram_delivery_failure(RequestError::Api(ApiError::BotBlocked)).kind(),
            DeliveryFailureKind::Rejected
        );
    }

    #[test]
    fn filters_only_commands_targeting_another_bot() {
        assert!(command_targets_other_bot("/new@other_bot", "assistant_bot"));
        assert!(!command_targets_other_bot(
            "/new@assistant_bot",
            "assistant_bot"
        ));
        assert!(!command_targets_other_bot(
            "alice@example.com",
            "assistant_bot"
        ));
    }

    #[test]
    fn strips_only_the_matching_target_before_shared_parsing() {
        let stripped =
            strip_matching_command_target(" /model@Assistant_Bot set companion", "assistant_bot")
                .unwrap();
        assert!(matches!(
            parse(&stripped),
            ParsedInput::Command(Command::Model(
                crate::model::commands::ModelCommand::Select { .. }
            ))
        ));
        assert!(strip_matching_command_target("/model@other companion", "assistant_bot").is_none());
        assert_eq!(
            parse("/model@assistant_bot companion"),
            ParsedInput::UnknownCommand
        );
    }

    #[test]
    fn renders_invites_and_api_tokens_once_without_network() {
        let token = ApiTokenSecret::from_test_value("secret-api-token");
        let messages = render_telegram_display(
            PlainDisplay {
                messages: vec!["API token created. This secret is shown only once.".into()],
                onboarding_link: Some(OnboardingLink {
                    token: "invite-token".into(),
                }),
                api_token: Some(PresentedApiToken { token }),
            },
            "assistant_bot",
        );
        let rendered = messages.join("\n");
        assert_eq!(rendered.matches("secret-api-token").count(), 1);
        assert!(rendered.contains("API token created."));
        assert!(rendered.contains("https://t.me/assistant_bot?start=invite-token"));
    }

    #[test]
    fn chunks_at_natural_and_unicode_safe_boundaries() {
        assert_eq!(split_message("hello", 10), vec!["hello"]);
        assert_eq!(split_message("abcd efgh", 6), vec!["abcd ", "efgh"]);
        assert_eq!(split_message("abcdefgh", 3), vec!["abc", "def", "gh"]);
        let message = "🙂🙂🙂 hello 世界世界";
        let chunks = split_message(message, 4);
        assert_eq!(chunks.concat(), message);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 4));
    }
}
