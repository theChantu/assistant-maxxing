//! Pasting where the terminal doesn't announce a paste. Windows consoles deliver pasted text as
//! one keypress per character, so the workspace would redraw after each one and an Enter inside
//! the text would send the message half-pasted. A burst of typed text that arrives together is
//! treated as a paste instead.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// The fewest keypresses arriving together that count as a paste. No one types this fast.
const MIN_BURST: usize = 3;
/// Text arriving this soon after a paste is the rest of it, delivered in a later batch.
const CONTINUATION: Duration = Duration::from_millis(50);

/// Whether a key event could be part of pasted text.
pub(super) fn is_text(event: &Event) -> bool {
    let Event::Key(key) = event else {
        return false;
    };
    key.kind == KeyEventKind::Release || character(key).is_some()
}

/// The character a key event types into pasted text.
fn character(key: &KeyEvent) -> Option<char> {
    if key.kind == KeyEventKind::Release {
        return None;
    }
    // AltGr arrives as Ctrl+Alt on Windows, and still types a character.
    let typing = key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
        || key
            .modifiers
            .contains(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Char(character) if typing => Some(character),
        KeyCode::Enter if typing => Some('\n'),
        KeyCode::Tab if typing => Some('\t'),
        _ => None,
    }
}

/// Recognises pasted text at the start of `events`, all of which arrived together. Returns the
/// text and how many events it used, or `None` when the events look typed.
pub(super) fn burst<'a>(
    events: impl IntoIterator<Item = &'a Event>,
    last_paste: Option<Instant>,
    now: Instant,
) -> Option<(String, usize)> {
    let mut text = String::new();
    let mut used = 0;
    let mut presses = 0;
    for event in events {
        if !is_text(event) {
            break;
        }
        used += 1;
        if let Event::Key(key) = event
            && let Some(character) = character(key)
        {
            text.push(character);
            presses += 1;
        }
    }
    let continuing = last_paste.is_some_and(|at| now.duration_since(at) <= CONTINUATION);
    (presses >= MIN_BURST || (continuing && presses > 0)).then_some((text, used))
}

#[cfg(test)]
mod tests {
    use crossterm::event::{MouseEvent, MouseEventKind};

    use super::*;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn typed(text: &str) -> Vec<Event> {
        text.chars()
            .map(|character| match character {
                '\n' => key(KeyCode::Enter),
                character => key(KeyCode::Char(character)),
            })
            .collect()
    }

    #[test]
    fn a_burst_of_text_is_one_paste_with_its_newlines() {
        let now = Instant::now();
        let mut events = typed("first line\nsecond");
        events.push(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }));
        let (text, used) = burst(&events, None, now).unwrap();
        assert_eq!(text, "first line\nsecond");
        assert_eq!(
            used,
            events.len() - 1,
            "the mouse event is handled on its own"
        );
    }

    #[test]
    fn typing_and_shortcuts_are_not_pastes() {
        let now = Instant::now();
        assert!(burst(&typed("hi"), None, now).is_none());
        assert!(
            burst(&typed("a\n"), None, now).is_none(),
            "Enter after a key still sends"
        );
        let shortcut = Event::Key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        assert!(burst(&[shortcut.clone(), shortcut.clone(), shortcut], None, now).is_none());
    }

    #[test]
    fn the_rest_of_a_paste_in_a_later_batch_still_pastes() {
        let now = Instant::now();
        let (text, _) = burst(&typed("\n"), Some(now - Duration::from_millis(10)), now).unwrap();
        assert_eq!(text, "\n", "an Enter at the end of the paste doesn't send");
        assert!(burst(&typed("\n"), Some(now - Duration::from_secs(1)), now).is_none());
    }
}
