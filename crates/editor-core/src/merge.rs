//! 3-Way Git merge conflict parser and resolver (supports standard and `diff3` markers).

use serde::{Deserialize, Serialize};

/// Resolution strategy for a single Git conflict hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeChoice {
    AcceptOurs,
    AcceptTheirs,
    AcceptBoth,
}

/// A parsed `<<<<<<<` ... `=======` ... `>>>>>>>` (with optional `|||||||` base) hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictHunk {
    pub index: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub ours_label: String,
    pub theirs_label: String,
    pub ours: String,
    pub base: Option<String>,
    pub theirs: String,
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Fast check for whether `text` contains at least one complete Git conflict hunk.
pub fn has_conflict_markers(text: &str) -> bool {
    text.contains("<<<<<<<") && text.contains("=======") && text.contains(">>>>>>>")
}

/// Parse all Git merge conflict hunks in `text`.
pub fn parse_conflict_markers(text: &str) -> Vec<ConflictHunk> {
    let mut hunks = Vec::new();
    let mut offset = 0usize;
    let mut line_no = 0usize;

    enum State {
        Outside,
        InOurs,
        InBase,
        InTheirs,
    }

    let mut state = State::Outside;
    let mut start_line = 0usize;
    let mut byte_start = 0usize;
    let mut ours_label = String::new();
    let mut ours = String::new();
    let mut base: Option<String> = None;
    let mut theirs = String::new();

    for raw_line in text.split_inclusive('\n') {
        line_no += 1;
        let line_len = raw_line.len();
        let trimmed = raw_line.trim_end_matches(['\r', '\n']);

        match state {
            State::Outside => {
                if let Some(rest) = trimmed.strip_prefix("<<<<<<<") {
                    state = State::InOurs;
                    start_line = line_no;
                    byte_start = offset;
                    ours_label = rest.trim().to_string();
                    ours.clear();
                    base = None;
                    theirs.clear();
                }
            }
            State::InOurs => {
                if trimmed.starts_with("|||||||") {
                    state = State::InBase;
                    base = Some(String::new());
                } else if trimmed.starts_with("=======") {
                    state = State::InTheirs;
                } else {
                    ours.push_str(raw_line);
                }
            }
            State::InBase => {
                if trimmed.starts_with("=======") {
                    state = State::InTheirs;
                } else if let Some(b) = base.as_mut() {
                    b.push_str(raw_line);
                }
            }
            State::InTheirs => {
                if let Some(rest) = trimmed.strip_prefix(">>>>>>>") {
                    hunks.push(ConflictHunk {
                        index: hunks.len(),
                        start_line,
                        end_line: line_no,
                        ours_label: std::mem::take(&mut ours_label),
                        theirs_label: rest.trim().to_string(),
                        ours: std::mem::take(&mut ours),
                        base: base.take(),
                        theirs: std::mem::take(&mut theirs),
                        byte_start,
                        byte_end: offset + line_len,
                    });
                    state = State::Outside;
                } else {
                    theirs.push_str(raw_line);
                }
            }
        }

        offset += line_len;
    }

    hunks
}

/// Resolve a single conflict hunk by its 0-based index, returning the updated document.
pub fn resolve_conflict(text: &str, hunk_index: usize, choice: MergeChoice) -> Option<String> {
    let hunks = parse_conflict_markers(text);
    let hunk = hunks.get(hunk_index)?;
    let replacement = render_choice(hunk, choice);
    let mut updated = String::with_capacity(text.len());
    updated.push_str(&text[..hunk.byte_start]);
    updated.push_str(&replacement);
    updated.push_str(&text[hunk.byte_end..]);
    Some(updated)
}

/// Resolve every conflict hunk in `text` using the same [`MergeChoice`].
pub fn resolve_all_conflicts(text: &str, choice: MergeChoice) -> String {
    let hunks = parse_conflict_markers(text);
    if hunks.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for hunk in &hunks {
        out.push_str(&text[cursor..hunk.byte_start]);
        out.push_str(&render_choice(hunk, choice));
        cursor = hunk.byte_end;
    }
    out.push_str(&text[cursor..]);
    out
}

fn render_choice(hunk: &ConflictHunk, choice: MergeChoice) -> String {
    match choice {
        MergeChoice::AcceptOurs => hunk.ours.clone(),
        MergeChoice::AcceptTheirs => hunk.theirs.clone(),
        MergeChoice::AcceptBoth => format!("{}{}", hunk.ours, hunk.theirs),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_DIFF3: &str = "\
fn greet() {
<<<<<<< HEAD
    println!(\"hello ours\");
||||||| base
    println!(\"hello base\");
=======
    println!(\"hello theirs\");
>>>>>>> feature/greet
}
";

    #[test]
    fn parses_diff3_conflict_markers_and_resolves_all_choices() {
        assert!(has_conflict_markers(SAMPLE_DIFF3));
        let hunks = parse_conflict_markers(SAMPLE_DIFF3);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].ours_label, "HEAD");
        assert_eq!(hunks[0].theirs_label, "feature/greet");
        assert_eq!(hunks[0].start_line, 2);
        assert_eq!(hunks[0].end_line, 8);
        assert!(hunks[0].base.as_deref().unwrap().contains("hello base"));

        let ours = resolve_conflict(SAMPLE_DIFF3, 0, MergeChoice::AcceptOurs).unwrap();
        assert!(!has_conflict_markers(&ours));
        assert!(ours.contains("hello ours"));
        assert!(!ours.contains("hello theirs"));

        let theirs = resolve_conflict(SAMPLE_DIFF3, 0, MergeChoice::AcceptTheirs).unwrap();
        assert!(theirs.contains("hello theirs"));
        assert!(!theirs.contains("hello ours"));

        let both = resolve_conflict(SAMPLE_DIFF3, 0, MergeChoice::AcceptBoth).unwrap();
        assert!(both.contains("hello ours"));
        assert!(both.contains("hello theirs"));
    }

    #[test]
    fn resolves_multiple_hunks_in_single_pass() {
        let doc = "a\n<<<<<<< HEAD\nx\n=======\ny\n>>>>>>> b\nmid\n<<<<<<< HEAD\n1\n=======\n2\n>>>>>>> b\nend\n";
        let resolved = resolve_all_conflicts(doc, MergeChoice::AcceptTheirs);
        assert_eq!(resolved, "a\ny\nmid\n2\nend\n");
    }
}
