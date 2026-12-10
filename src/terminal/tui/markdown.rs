use pulldown_cmark::CodeBlockKind;

use super::*;

/// Turns a reply's markdown into styled lines that fit `width` columns.
pub(super) struct MarkdownRenderer {
    width: usize,
    lines: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    heading: Option<HeadingLevel>,
    strong_depth: usize,
    emphasis_depth: usize,
    strikethrough_depth: usize,
    quote_depth: usize,
    lists: Vec<Option<u64>>,
    links: Vec<String>,
    /// The language and text of the code block being read.
    code: Option<(String, String)>,
    table: Option<Table>,
}

/// A table being read: rows of cells, each cell a run of styled text.
#[derive(Default)]
struct Table {
    rows: Vec<Vec<Vec<Span<'static>>>>,
    header_rows: usize,
    row: Vec<Vec<Span<'static>>>,
    cell: Vec<Span<'static>>,
}

impl MarkdownRenderer {
    pub(super) fn new(width: usize) -> Self {
        Self {
            width: width.max(8),
            lines: Vec::new(),
            spans: Vec::new(),
            heading: None,
            strong_depth: 0,
            emphasis_depth: 0,
            strikethrough_depth: 0,
            quote_depth: 0,
            lists: Vec::new(),
            links: Vec::new(),
            code: None,
            table: None,
        }
    }

    pub(super) fn render(mut self, markdown: &str) -> Vec<Line<'static>> {
        let options =
            Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
        for event in Parser::new_ext(markdown, options) {
            self.event(event);
        }
        // A reply still streaming may stop inside a code block.
        if self.code.is_some() {
            self.end(TagEnd::CodeBlock);
        }
        self.flush_line();
        while self.lines.last().is_some_and(|line| line.spans.is_empty()) {
            self.lines.pop();
        }
        self.lines
    }

    fn event(&mut self, event: MarkdownEvent<'_>) {
        if let Some((_, code)) = &mut self.code {
            match event {
                MarkdownEvent::Text(text) => code.push_str(&text),
                MarkdownEvent::End(TagEnd::CodeBlock) => self.end(TagEnd::CodeBlock),
                _ => {}
            }
            return;
        }
        match event {
            MarkdownEvent::Start(tag) => self.start(tag),
            MarkdownEvent::End(tag) => self.end(tag),
            MarkdownEvent::Text(text) => self.push_text(&text, self.text_style()),
            MarkdownEvent::Code(code) => self.push_text(
                &code,
                theme::fg(Role::Warning).bg(Role::CodeBackground.color()),
            ),
            MarkdownEvent::SoftBreak => self.push_text(" ", self.text_style()),
            MarkdownEvent::HardBreak => self.flush_line(),
            MarkdownEvent::Rule => {
                self.flush_line();
                self.spans.push(Span::styled(
                    "─".repeat(self.width.min(48)),
                    theme::fg(Role::Border),
                ));
                self.flush_line();
            }
            MarkdownEvent::TaskListMarker(checked) => {
                self.push_text(if checked { "☑ " } else { "☐ " }, theme::fg(Role::Accent))
            }
            MarkdownEvent::FootnoteReference(reference) => {
                self.push_text(&format!("[{reference}]"), theme::fg(Role::Link))
            }
            MarkdownEvent::Html(html) | MarkdownEvent::InlineHtml(html) => {
                self.push_text(&html, theme::muted())
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush_line();
                self.heading = Some(level);
            }
            Tag::BlockQuote(_) => {
                self.flush_line();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush_line();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((language, String::new()));
            }
            Tag::List(start) => {
                self.flush_line();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush_line();
                self.add_container_prefix();
                for _ in 1..self.lists.len() {
                    self.spans.push(Span::raw("  "));
                }
                let marker = match self.lists.last_mut() {
                    Some(Some(next)) => {
                        let marker = format!("{next}. ");
                        *next = next.saturating_add(1);
                        marker
                    }
                    _ => "• ".to_owned(),
                };
                self.spans
                    .push(Span::styled(marker, theme::fg(Role::Accent)));
            }
            Tag::Strong => self.strong_depth += 1,
            Tag::Emphasis => self.emphasis_depth += 1,
            Tag::Strikethrough => self.strikethrough_depth += 1,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push(dest_url.into_string());
            }
            Tag::Table(_) => {
                self.flush_line();
                self.table = Some(Table::default());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_line();
                if self.lists.is_empty() {
                    self.blank_line();
                }
            }
            TagEnd::Heading(_) => {
                self.flush_line();
                self.blank_line();
                self.heading = None;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_line();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                self.blank_line();
            }
            TagEnd::CodeBlock => {
                if let Some((language, code)) = self.code.take() {
                    self.code_block(&language, &code);
                }
                self.blank_line();
            }
            TagEnd::List(_) => {
                self.flush_line();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank_line();
                }
            }
            TagEnd::Item => self.flush_line(),
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table {
                    let cell = std::mem::take(&mut table.cell);
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    table.rows.push(row);
                    if tag == TagEnd::TableHead {
                        table.header_rows = table.rows.len();
                    }
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.render_table(table);
                }
                self.blank_line();
            }
            TagEnd::Strong => self.strong_depth = self.strong_depth.saturating_sub(1),
            TagEnd::Emphasis => self.emphasis_depth = self.emphasis_depth.saturating_sub(1),
            TagEnd::Strikethrough => {
                self.strikethrough_depth = self.strikethrough_depth.saturating_sub(1);
            }
            TagEnd::Link | TagEnd::Image => {
                if let Some(destination) = self.links.pop()
                    && !destination.is_empty()
                {
                    self.push_text(&format!(" ({destination})"), theme::muted());
                }
            }
            _ => {}
        }
    }

    /// A code block on its own background, with its language above it and highlighting when
    /// the language is known.
    fn code_block(&mut self, language: &str, code: &str) {
        let code = code.strip_suffix('\n').unwrap_or(code);
        let background = Role::CodeBackground.color();
        let rows: Vec<Vec<(Style, String)>> = super::highlight::highlight(code, language)
            .unwrap_or_else(|| {
                code.lines()
                    .map(|line| vec![(theme::fg(Role::Warning), line.to_owned())])
                    .collect()
            });
        let content_width = rows
            .iter()
            .map(|pieces| {
                pieces
                    .iter()
                    .map(|(_, text)| wrap::width(text))
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0)
            .max(wrap::width(language) + 1);
        let block_width = (content_width + 2).min(self.width);
        if !language.is_empty() {
            self.lines.push(Line::from(Span::styled(
                format!(" {language}"),
                theme::muted().add_modifier(Modifier::ITALIC),
            )));
        }
        for pieces in rows {
            let mut spans = vec![Span::styled(" ", Style::default().bg(background))];
            let mut used = 1;
            for (style, text) in pieces {
                used += wrap::width(&text);
                spans.push(Span::styled(text, style.bg(background)));
            }
            if used < block_width {
                spans.push(Span::styled(
                    " ".repeat(block_width - used),
                    Style::default().bg(background),
                ));
            }
            self.lines.push(Line::from(spans));
        }
    }

    /// A table with aligned columns inside box-drawing borders. One too wide for the screen
    /// falls back to rows of cells separated by bars.
    fn render_table(&mut self, table: Table) {
        let columns = table.rows.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return;
        }
        let cell_width = |cell: &Vec<Span<'static>>| {
            cell.iter()
                .map(|span| wrap::width(&span.content))
                .sum::<usize>()
        };
        let widths = (0..columns)
            .map(|column| {
                table
                    .rows
                    .iter()
                    .filter_map(|row| row.get(column))
                    .map(cell_width)
                    .max()
                    .unwrap_or(0)
            })
            .collect::<Vec<_>>();
        let border = theme::fg(Role::Border);
        let total = widths.iter().sum::<usize>() + columns * 3 + 1;
        if total > self.width {
            for row in table.rows {
                let mut spans = Vec::new();
                for (index, cell) in row.into_iter().enumerate() {
                    if index > 0 {
                        spans.push(Span::styled(" │ ", border));
                    }
                    spans.extend(cell);
                }
                self.lines.push(Line::from(spans));
            }
            return;
        }
        let rule = |left: &str, middle: &str, right: &str| {
            let mut text = left.to_owned();
            for (index, width) in widths.iter().enumerate() {
                if index > 0 {
                    text.push_str(middle);
                }
                text.push_str(&"─".repeat(width + 2));
            }
            text.push_str(right);
            Line::from(Span::styled(text, border))
        };
        self.lines.push(rule("┌", "┬", "┐"));
        for (index, row) in table.rows.into_iter().enumerate() {
            if index == table.header_rows && index > 0 {
                self.lines.push(rule("├", "┼", "┤"));
            }
            let mut spans = vec![Span::styled("│", border)];
            for (column, width) in widths.iter().enumerate() {
                let cell = row.get(column).cloned().unwrap_or_default();
                let used = cell_width(&cell);
                spans.push(Span::raw(" "));
                for span in cell {
                    let style = if index < table.header_rows {
                        span.style.add_modifier(Modifier::BOLD)
                    } else {
                        span.style
                    };
                    spans.push(Span::styled(span.content, style));
                }
                spans.push(Span::raw(" ".repeat(width - used + 1)));
                spans.push(Span::styled("│", border));
            }
            self.lines.push(Line::from(spans));
        }
        self.lines.push(rule("└", "┴", "┘"));
    }

    fn text_style(&self) -> Style {
        let mut style = match self.heading {
            Some(HeadingLevel::H1) => theme::fg(Role::Heading1),
            Some(HeadingLevel::H2) => theme::fg(Role::Heading2),
            Some(_) => theme::fg(Role::Heading3),
            None if !self.links.is_empty() => theme::fg(Role::Link),
            None => Style::default(),
        };
        if self.heading.is_some() || self.strong_depth > 0 {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.emphasis_depth > 0 {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if self.strikethrough_depth > 0 {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        if !self.links.is_empty() {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        style
    }

    fn push_text(&mut self, text: &str, style: Style) {
        if let Some(table) = &mut self.table {
            table
                .cell
                .push(Span::styled(text.replace('\n', " "), style));
            return;
        }
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                self.flush_line();
            }
            if !part.is_empty() {
                self.add_container_prefix();
                self.spans.push(Span::styled(part.to_owned(), style));
            }
        }
    }

    fn add_container_prefix(&mut self) {
        if self.spans.is_empty() && self.quote_depth > 0 {
            self.spans.push(Span::styled(
                "▎ ".repeat(self.quote_depth),
                theme::fg(Role::Border),
            ));
        }
    }

    fn flush_line(&mut self) {
        if !self.spans.is_empty() {
            self.lines.push(Line::from(std::mem::take(&mut self.spans)));
        }
    }

    fn blank_line(&mut self) {
        self.flush_line();
        if self.lines.last().is_some_and(|line| !line.spans.is_empty()) {
            self.lines.push(Line::default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn code_blocks_sit_on_a_padded_background_under_their_language() {
        let lines = MarkdownRenderer::new(40).render("```rust\nlet x = 1;\nx\n```");
        assert_eq!(text(&lines[0]), " rust");
        assert_eq!(text(&lines[1]), " let x = 1; ");
        assert_eq!(
            text(&lines[2]).chars().count(),
            text(&lines[1]).chars().count()
        );
        assert!(
            lines[1]
                .spans
                .iter()
                .all(|span| span.style.bg == Some(Role::CodeBackground.color()))
        );
        let colours = lines[1]
            .spans
            .iter()
            .filter(|span| !span.content.trim().is_empty())
            .filter_map(|span| span.style.fg)
            .collect::<std::collections::HashSet<_>>();
        assert!(colours.len() >= 2, "highlighted: {colours:?}");
    }

    #[test]
    fn an_unfinished_code_block_still_renders() {
        let lines = MarkdownRenderer::new(40).render("Look:\n\n```\nstill typing");
        assert_eq!(text(lines.last().unwrap()), " still typing ");
    }

    #[test]
    fn tables_align_columns_inside_borders_with_wide_characters() {
        let lines = MarkdownRenderer::new(60)
            .render("| Name | Due |\n|---|---|\n| 日本 | today |\n| Milk | 3 |");
        let rows = lines.iter().map(text).collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                "┌──────┬───────┐",
                "│ Name │ Due   │",
                "├──────┼───────┤",
                "│ 日本 │ today │",
                "│ Milk │ 3     │",
                "└──────┴───────┘",
            ]
        );
        assert!(
            lines[1]
                .spans
                .iter()
                .any(|span| span.content == "Name"
                    && span.style.add_modifier.contains(Modifier::BOLD))
        );
    }

    #[test]
    fn a_table_too_wide_for_the_screen_falls_back_to_bars() {
        let lines = MarkdownRenderer::new(10).render("| aaaaaa | bbbbbb |\n|---|---|\n| c | d |");
        assert_eq!(text(&lines[0]), "aaaaaa │ bbbbbb");
    }
}
