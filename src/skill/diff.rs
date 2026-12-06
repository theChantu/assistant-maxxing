//! Line diffs between skill revisions, so an owner reviews what changed rather than
//! rereading the whole procedure.

use std::fmt::Write;

/// Unchanged lines kept around each change; longer unchanged runs are collapsed.
const CONTEXT_LINES: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Same,
    Removed,
    Added,
}

/// Renders a line diff: `- ` removed, `+ ` added, and `  ` unchanged context.
/// Returns `None` when the texts are identical.
pub(crate) fn line_diff(old: &str, new: &str) -> Option<String> {
    if old == new {
        return None;
    }
    let lines = diff_lines(
        &old.lines().collect::<Vec<_>>(),
        &new.lines().collect::<Vec<_>>(),
    );
    let near_change = |index: usize| {
        let start = index.saturating_sub(CONTEXT_LINES);
        let end = (index + CONTEXT_LINES + 1).min(lines.len());
        lines[start..end]
            .iter()
            .any(|(change, _)| *change != Change::Same)
    };
    let mut text = String::new();
    let mut hidden = 0;
    for (index, (change, line)) in lines.iter().enumerate() {
        if *change == Change::Same && !near_change(index) {
            hidden += 1;
            continue;
        }
        if hidden > 0 {
            let _ = writeln!(text, "  … {hidden} unchanged line(s)");
            hidden = 0;
        }
        let marker = match change {
            Change::Same => "  ",
            Change::Removed => "- ",
            Change::Added => "+ ",
        };
        let _ = writeln!(text, "{marker}{line}");
    }
    if hidden > 0 {
        let _ = writeln!(text, "  … {hidden} unchanged line(s)");
    }
    Some(text.trim_end().to_owned())
}

/// A longest-common-subsequence diff. Skill instructions are at most 12 KiB, so the
/// quadratic table stays small.
fn diff_lines<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Change, &'a str)> {
    let mut common = vec![vec![0_u32; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            common[i][j] = if old[i] == new[j] {
                common[i + 1][j + 1] + 1
            } else {
                common[i + 1][j].max(common[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut lines = Vec::with_capacity(old.len() + new.len());
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            lines.push((Change::Same, old[i]));
            i += 1;
            j += 1;
        } else if i < old.len() && (j == new.len() || common[i + 1][j] >= common[i][j + 1]) {
            // Prefer removals on ties so a replaced line reads as `-` then `+`.
            lines.push((Change::Removed, old[i]));
            i += 1;
        } else {
            lines.push((Change::Added, new[j]));
            j += 1;
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_text_has_no_diff() {
        assert_eq!(line_diff("a\nb", "a\nb"), None);
    }

    #[test]
    fn shows_changes_with_one_line_of_context_and_collapses_the_rest() {
        let old = "1\n2\n3\n4\nfees: zero\n6\n7\n8";
        let new = "1\n2\n3\n4\nfees: unknown\n6\n7\n8\nreport commute";

        assert_eq!(
            line_diff(old, new).unwrap(),
            "  … 3 unchanged line(s)\n  4\n- fees: zero\n+ fees: unknown\n  6\n  … 1 unchanged line(s)\n  8\n+ report commute"
        );
    }

    #[test]
    fn handles_insertions_and_removals_at_the_edges() {
        assert_eq!(line_diff("", "new").unwrap(), "+ new");
        assert_eq!(line_diff("old\nkeep", "keep").unwrap(), "- old\n  keep");
    }
}
