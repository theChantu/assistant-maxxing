//! `/moment`: save, find, edit, and forget moments worth remembering.

use chrono::NaiveDate;

use super::{
    AddMomentOutcome, MomentError, MomentId, NewMoment, Recall, Source, parse_date, presentation,
};
use crate::command::{args::productivity_idempotency_key, prelude::*};

const ADD_USAGE: &str = "Usage: /moment add [YYYY-MM-DD] <what happened>";
const EMPTY: &str = "No moments yet. Save one with /moment add [YYYY-MM-DD] <what happened>.";

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("moment", "/moment", ArgumentCount::Exactly(0), |_| {
        Command::Moment(MomentCommand::List)
    }),
    spec(
        "moment add",
        "/moment add [YYYY-MM-DD] <what happened>",
        ArgumentCount::Any,
        |args| Command::Moment(MomentCommand::Add { text: args.text() }),
    ),
    spec(
        "moment search",
        "/moment search <words>",
        ArgumentCount::Any,
        |args| Command::Moment(MomentCommand::Search { query: args.text() }),
    ),
    spec(
        "moment show",
        "/moment show <id>",
        ArgumentCount::AtMost(1),
        |args| Command::Moment(MomentCommand::Show { id: args.first() }),
    ),
    spec(
        "moment edit",
        "/moment edit <id> <what happened>",
        ArgumentCount::Any,
        |args| {
            Command::Moment(MomentCommand::Edit {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "moment date",
        "/moment date <id> <YYYY-MM-DD>",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Moment(MomentCommand::Date {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "moment forget",
        "/moment forget <id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Moment(MomentCommand::Forget {
                arguments: args.text(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum MomentCommand {
    List,
    Add { text: String },
    Search { query: String },
    Show { id: Option<String> },
    Edit { arguments: String },
    Date { arguments: String },
    Forget { arguments: String },
}

impl MomentCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::List => "ListMoments",
            Self::Add { .. } => "AddMoment",
            Self::Search { .. } => "SearchMoments",
            Self::Show { .. } => "ShowMoment",
            Self::Edit { .. } => "EditMoment",
            Self::Date { .. } => "DateMoment",
            Self::Forget { .. } => "ForgetMoment",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List | Self::Search { .. } | Self::Show { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

/// `[YYYY-MM-DD] <text>`: the date when it is given, otherwise `today`.
fn dated_text(arguments: &str, today: NaiveDate) -> (NaiveDate, &str) {
    let arguments = arguments.trim();
    match split_argument(arguments) {
        Some((first, rest)) => match parse_date(first) {
            Some(date) => (date, rest),
            None => (today, arguments),
        },
        None => (today, arguments),
    }
}

fn moment_id(value: &str) -> Option<MomentId> {
    value.parse().ok()
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: MomentCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    let store = services.moments();
    let today = context.now.with_timezone(&user.timezone).date_naive();
    match command {
        MomentCommand::List => {
            let moments = store.list(user.id).await.map_err(moment_error)?;
            Ok(CommandOutcome {
                window: Some(presentation::moment_window(
                    "Moments", "/moment", &moments, today,
                )),
                ..display(presentation::moments(&moments, EMPTY, today))
            })
        }
        MomentCommand::Search { query } => {
            if query.trim().is_empty() {
                return Ok(validation("Usage: /moment search <words>"));
            }
            let recall = Recall {
                query: Some(query.clone()),
                ..Recall::default()
            };
            let moments = store
                .recall(user.id, &recall, super::MAX_LISTED)
                .await
                .map_err(moment_error)?;
            Ok(CommandOutcome {
                window: Some(presentation::moment_window(
                    "Moments found",
                    &format!("/moment search {}", query.trim()),
                    &moments,
                    today,
                )),
                ..display(presentation::moments(&moments, "No moments match.", today))
            })
        }
        MomentCommand::Add { text } => {
            let (happened_on, text) = dated_text(&text, today);
            if text.is_empty() {
                return Ok(validation(ADD_USAGE));
            }
            let key = productivity_idempotency_key("moment", &context.origin.source, "add");
            let Ok(request) =
                NewMoment::new(user.id, happened_on, text, Source::Owner, &key, context.now)
            else {
                return Ok(validation(
                    "A moment is one line of at most 300 bytes. Usage: /moment add [YYYY-MM-DD] <what happened>",
                ));
            };
            match store.add(&request).await {
                Ok(AddMomentOutcome::Created(moment) | AddMomentOutcome::Existing(moment)) => {
                    Ok(mutated(format!(
                        "Remembered, on {}.",
                        crate::command::readable::short_date(moment.happened_on, today)
                    )))
                }
                Ok(AddMomentOutcome::IdempotencyConflict) => {
                    Ok(conflict("This request conflicts with an earlier one."))
                }
                Err(error) => moment_failure(error),
            }
        }
        MomentCommand::Show { id } => {
            let Some(id) = id.as_deref().and_then(moment_id) else {
                return Ok(validation("Usage: /moment show <id>"));
            };
            match store.find(user.id, id).await.map_err(moment_error)? {
                Some(moment) => Ok(CommandOutcome {
                    window: Some(presentation::moment_detail_window(&moment, today)),
                    ..display(presentation::moment(&moment, today))
                }),
                None => Ok(not_found("Moment not found.")),
            }
        }
        MomentCommand::Edit { arguments } => {
            let Some((id, text)) = split_argument(&arguments) else {
                return Ok(validation("Usage: /moment edit <id> <what happened>"));
            };
            let Some(id) = moment_id(id) else {
                return Ok(validation("Usage: /moment edit <id> <what happened>"));
            };
            match store.edit(user.id, id, Some(text), None, context.now).await {
                Ok(_) => Ok(mutated("Moment updated.")),
                Err(error) => moment_failure(error),
            }
        }
        MomentCommand::Date { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, date] = fields.as_slice() else {
                return Ok(validation("Usage: /moment date <id> <YYYY-MM-DD>"));
            };
            let (Some(id), Some(date)) = (moment_id(id), parse_date(date)) else {
                return Ok(validation("Usage: /moment date <id> <YYYY-MM-DD>"));
            };
            match store.edit(user.id, id, None, Some(date), context.now).await {
                Ok(moment) => Ok(mutated(format!(
                    "Moved to {}.",
                    crate::command::readable::short_date(moment.happened_on, today)
                ))),
                Err(error) => moment_failure(error),
            }
        }
        MomentCommand::Forget { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /moment forget <id> confirm"));
            };
            let Some(id) = moment_id(id) else {
                return Ok(validation("Usage: /moment forget <id> confirm"));
            };
            if store.forget(user.id, id).await.map_err(moment_error)? {
                Ok(mutated("Moment forgotten."))
            } else {
                Ok(not_found("Moment not found."))
            }
        }
    }
}

fn moment_failure(error: MomentError) -> Result<CommandOutcome, CommandError> {
    match error {
        MomentError::InvalidInput => Ok(validation("A moment is one line of at most 300 bytes.")),
        MomentError::Limit => Ok(conflict(
            "You have 500 moments saved. Forget some with /moment forget <id> confirm first.",
        )),
        MomentError::NotFound => Ok(not_found("Moment not found.")),
        error => Err(moment_error(error)),
    }
}

fn moment_error(error: MomentError) -> CommandError {
    CommandError::internal(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moment::store::tests::date;

    #[test]
    fn a_leading_date_is_optional() {
        let today = date("2026-12-10");
        assert_eq!(
            dated_text("2026-11-15 Hiked with Sam", today),
            (date("2026-11-15"), "Hiked with Sam")
        );
        assert_eq!(
            dated_text("Hiked with Sam", today),
            (today, "Hiked with Sam")
        );
        assert_eq!(dated_text("2026-11-15", today), (today, "2026-11-15"));
    }
}
