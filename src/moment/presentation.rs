//! How moments are shown to the owner: as text, and as a window to edit or forget them.

use chrono::{Datelike, NaiveDate};

use crate::command::{
    presentation::one_line,
    window::{After, Window, WindowAction, WindowItem},
};

use super::Moment;

/// A moment's date at a glance: "Nov 15", with the year when it isn't this year.
pub(crate) fn day_label(date: NaiveDate, today: NaiveDate) -> String {
    if date.year() == today.year() {
        date.format("%b %-d").to_string()
    } else {
        date.format("%b %-d %Y").to_string()
    }
}

pub(crate) fn moments(moments: &[Moment], empty: &str) -> String {
    if moments.is_empty() {
        return empty.to_owned();
    }
    let mut output = String::from("Moments:");
    for moment in moments {
        output.push_str(&format!(
            "\n{} | {} | {}",
            moment.happened_on,
            one_line(&moment.text),
            moment.id
        ));
    }
    output
}

pub(crate) fn moment(moment: &Moment) -> String {
    format!(
        "Moment {}\nDate: {}\nSaved by: {}\n{}",
        moment.id,
        moment.happened_on,
        moment.source.as_str(),
        one_line(&moment.text)
    )
}

/// Moments to browse, from `/moment` or `/moment search`.
pub(crate) fn moment_window(
    title: &str,
    source: &str,
    moments: &[Moment],
    today: NaiveDate,
) -> Window {
    let mut window = Window::new(title, source)
        .empty("No moments yet. Save one with /moment add [YYYY-MM-DD] <what happened>.");
    for moment in moments {
        let mut item = WindowItem::new(one_line(&moment.text))
            .meta(day_label(moment.happened_on, today))
            .detail(format!("Saved by the {}", moment.source.as_str()));
        item.actions = moment_actions(moment);
        window = window.item(item);
    }
    window
}

/// One moment, from `/moment show`.
pub(crate) fn moment_detail_window(moment: &Moment) -> Window {
    Window::new("Moment", format!("/moment show {}", moment.id))
        .intro(self::moment(moment))
        .actions(moment_actions(moment))
}

fn moment_actions(moment: &Moment) -> Vec<WindowAction> {
    let id = &moment.id;
    vec![
        WindowAction::new("Edit", format!("/moment edit {id} "), After::Refresh)
            .asking("What happened", one_line(&moment.text)),
        WindowAction::new("Change date", format!("/moment date {id} "), After::Refresh)
            .asking("Date, as YYYY-MM-DD", moment.happened_on.to_string()),
        WindowAction::new(
            "Forget",
            format!("/moment forget {id} confirm"),
            After::Refresh,
        )
        .confirmed(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moment::{
        Source,
        store::tests::{date, now},
    };

    #[test]
    fn the_moment_window_shows_dates_and_edits_prefilled() {
        let moment = Moment {
            id: crate::moment::MomentId::new(),
            happened_on: date("2026-11-15"),
            text: "Hiked Mount Tam with Sam".into(),
            source: Source::Owner,
            created_at: now(),
            updated_at: now(),
        };
        let today = date("2026-12-10");
        let window = moment_window("Moments", "/moment", std::slice::from_ref(&moment), today);
        crate::command::window::assert_commands_parse(&window);
        let item = &window.items[0];
        assert_eq!(item.meta.as_deref(), Some("Nov 15"));
        assert_eq!(item.actions[0].input.as_ref().unwrap().initial, moment.text);
        assert_eq!(
            item.actions[1].input.as_ref().unwrap().initial,
            "2026-11-15"
        );
        assert!(item.actions[2].confirm && item.actions[2].command.ends_with(" confirm"));
        assert_eq!(day_label(date("2025-11-15"), today), "Nov 15 2025");

        let detail = moment_detail_window(&moment);
        crate::command::window::assert_commands_parse(&detail);
        assert!(detail.intro.unwrap().contains("Date: 2026-11-15"));
        assert!(moments(&[], "None.").starts_with("None."));
    }
}
