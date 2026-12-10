//! The reply being written right now, built from the turn's progress events.

use std::time::Instant;

use tokio::sync::mpsc;

use crate::conversation::progress::TurnEvent;

use super::motion::Reveal;

/// A tool the assistant used during the turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ToolActivity {
    pub(super) name: String,
    /// `None` while it runs, then whether it worked.
    pub(super) ok: Option<bool>,
    pub(super) started: Instant,
}

/// What the terminal shows of a chat turn before its reply is final.
pub(super) struct LiveReply {
    events: mpsc::UnboundedReceiver<TurnEvent>,
    pub(super) reveal: Reveal,
    pub(super) tools: Vec<ToolActivity>,
}

impl LiveReply {
    pub(super) fn new(events: mpsc::UnboundedReceiver<TurnEvent>) -> Self {
        Self {
            events,
            reveal: Reveal::default(),
            tools: Vec::new(),
        }
    }

    /// Applies every event that has arrived, then moves the text on by one frame.
    pub(super) fn advance(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.apply(event);
        }
        self.reveal.tick();
    }

    pub(super) fn apply(&mut self, event: TurnEvent) {
        match event {
            TurnEvent::Thinking => {}
            TurnEvent::Text { text } => self.reveal.push(&text),
            TurnEvent::TextReset => self.reveal.reset(),
            TurnEvent::ToolStarted { name } => self.tools.push(ToolActivity {
                name,
                ok: None,
                started: Instant::now(),
            }),
            TurnEvent::ToolFinished { name, ok } => {
                if let Some(tool) = self
                    .tools
                    .iter_mut()
                    .rev()
                    .find(|tool| tool.name == name && tool.ok.is_none())
                {
                    tool.ok = Some(ok);
                }
            }
        }
    }

    /// The tool that started most recently, for the spinner line.
    /// The tool running now, if any.
    pub(super) fn current_tool(&self) -> Option<&ToolActivity> {
        self.tools.iter().rev().find(|tool| tool.ok.is_none())
    }

    /// Markdown for the reply so far: one line per tool used, then the text written so far.
    pub(super) fn markdown(&self) -> String {
        let tools = self
            .tools
            .iter()
            .map(|tool| {
                let status = match tool.ok {
                    None => "…",
                    Some(true) => "✓",
                    Some(false) => "✗",
                };
                format!("⎿ {} {status}", tool.name)
            })
            .collect::<Vec<_>>()
            .join("  \n");
        match (tools.is_empty(), self.reveal.visible()) {
            (true, text) => text.to_owned(),
            (false, "") => tools,
            (false, text) => format!("{tools}\n\n{text}"),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.reveal.is_empty() && self.tools.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> (mpsc::UnboundedSender<TurnEvent>, LiveReply) {
        let (sender, receiver) = mpsc::unbounded_channel();
        (sender, LiveReply::new(receiver))
    }

    #[test]
    fn tools_and_streamed_text_build_up_the_live_reply() {
        let (sender, mut live) = live();
        assert!(live.is_empty());
        for event in [
            TurnEvent::Thinking,
            TurnEvent::Text {
                text: "Let me check.".into(),
            },
            TurnEvent::TextReset,
            TurnEvent::ToolStarted {
                name: "list_todos".into(),
            },
        ] {
            sender.send(event).unwrap();
        }
        live.advance();
        assert_eq!(
            live.current_tool().map(|tool| tool.name.as_str()),
            Some("list_todos")
        );
        assert_eq!(live.markdown(), "⎿ list_todos …");

        sender
            .send(TurnEvent::ToolFinished {
                name: "list_todos".into(),
                ok: true,
            })
            .unwrap();
        sender.send(TurnEvent::Text { text: "Two".into() }).unwrap();
        live.advance();
        assert!(live.current_tool().is_none());
        assert_eq!(live.markdown(), "⎿ list_todos ✓\n\nTwo");
    }

    #[test]
    fn a_failed_tool_is_marked() {
        let (_sender, mut live) = live();
        live.apply(TurnEvent::ToolStarted {
            name: "web_search".into(),
        });
        live.apply(TurnEvent::ToolFinished {
            name: "web_search".into(),
            ok: false,
        });
        assert_eq!(live.markdown(), "⎿ web_search ✗");
    }
}
