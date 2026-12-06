use sea_orm::FromQueryResult;
use serde::Serialize;

pub(crate) const MAX_QUERY_CHARS: usize = 100;

pub(crate) struct HistoryQuery<'a>(&'a str);

impl<'a> HistoryQuery<'a> {
    pub(crate) fn parse(text: &'a str) -> Option<Self> {
        let text = text.trim();
        (!text.is_empty() && text.chars().count() <= MAX_QUERY_CHARS && !text.contains('\0'))
            .then_some(Self(text))
    }

    pub(super) fn text(&self) -> &str {
        self.0
    }
}

#[derive(FromQueryResult, Serialize)]
pub(crate) struct HistoryMatch {
    pub(crate) conversation_id: String,
    pub(crate) date_utc: String,
    pub(crate) role: String,
    pub(crate) excerpt: String,
}
