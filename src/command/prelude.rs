//! What every command handler needs: the services, the command context, spec building, and
//! the outcome and argument helpers.

pub(crate) use super::{
    CommandContext,
    args::{positive_u32, split_argument, valid_uuid},
    catalog::{ArgumentCount, CommandSpec, spec},
    outcome::{
        CommandError, CommandOutcome, conflict, display, forbidden, input_too_large, mutated,
        not_found, validation,
    },
    parser::{Command, CommandClass},
};
pub(crate) use crate::application::ApplicationServices;
