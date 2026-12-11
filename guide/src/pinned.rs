//! The reading order an author wrote in the change's description. It
//! decides the order of the files it names; the explanations still come
//! from the model.

use crate::Entry;

/// `entries` with the pinned files first, in the description's order. A
/// pinned file the model left out has no reason and no notes.
pub(crate) fn with_pinned_first(entries: Vec<Entry>, pinned: &[String]) -> Vec<Entry> {
    let mut ordered: Vec<Entry> = pinned
        .iter()
        .map(|pin| {
            let from_model = entries.iter().find(|entry| &entry.path == pin);
            Entry {
                path: pin.clone(),
                reason: from_model
                    .map(|entry| entry.reason.clone())
                    .unwrap_or_default(),
                notes: from_model
                    .map(|entry| entry.notes.clone())
                    .unwrap_or_default(),
            }
        })
        .collect();
    ordered.extend(
        entries
            .into_iter()
            .filter(|entry| !pinned.contains(&entry.path)),
    );
    ordered
}

/// The files the description's reading order names in backticks, in its
/// order, each once.
pub(crate) fn order_from_description(description: &str, known: &[String]) -> Vec<String> {
    let Some(section) = order_section(description) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let mut rest = section;
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('`') else {
            break;
        };
        let token = &after[..end];
        if let Some(path) = resolve_path(token, known)
            && !paths.contains(&path)
        {
            paths.push(path);
        }
        rest = &after[end + 1..];
    }
    paths
}

fn order_section(description: &str) -> Option<&str> {
    let lower = description.to_ascii_lowercase();
    let start = [
        "review order",
        "reading order",
        "read in this order",
        "suggested order",
    ]
    .iter()
    .filter_map(|phrase| lower.find(phrase))
    .min()?;
    let section = &description[start..];
    // A paragraph ends at a blank line. A heading such as "## Review order"
    // names no file itself, so the blank line after it does not end the
    // section; the list below it does.
    let mut end = section.len();
    let mut seen_text_line = false;
    let mut offset = 0;
    for line in section.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if seen_text_line {
                end = offset;
                break;
            }
        } else if offset > 0 && trimmed.starts_with('#') {
            end = offset;
            break;
        } else if offset > 0 || trimmed.contains('`') {
            seen_text_line = true;
        }
        offset += line.len();
    }
    Some(&section[..end])
}

/// The file of the diff that `token` names, if exactly one does: by its
/// whole path, by a unique suffix, or as `start...end`.
fn resolve_path(token: &str, known: &[String]) -> Option<String> {
    let token = token.trim().trim_start_matches("./");
    if token.is_empty() || !token.contains('.') {
        return None;
    }
    let matches: Vec<&String> = if let Some((prefix, suffix)) = token.split_once("...") {
        known
            .iter()
            .filter(|path| {
                let path = path.as_str();
                path.starts_with(prefix.trim_end_matches('/'))
                    && path.ends_with(suffix.trim_start_matches('/'))
            })
            .collect()
    } else {
        let exact: Vec<&String> = known.iter().filter(|path| path.as_str() == token).collect();
        if !exact.is_empty() {
            exact
        } else {
            known
                .iter()
                .filter(|path| {
                    let path = path.as_str();
                    path.ends_with(token) && path[..path.len() - token.len()].ends_with('/')
                })
                .collect()
        }
    };
    match matches.as_slice() {
        [path] => Some((*path).clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Note;

    #[test]
    fn description_labels_never_replace_generated_explanations() {
        let known = vec![
            "docs/a.md".to_string(),
            "src/b.rs".to_string(),
            "src/c.rs".to_string(),
        ];
        let pinned = order_from_description(
            "**Review order:** `src/b.rs` (`read_state`) → `a.md` \
             (when a run reads again) → `ada/graph.py` (metadata on each call) → `src/b.rs`.",
            &known,
        );
        assert_eq!(pinned, ["src/b.rs", "docs/a.md"]);
        let model = vec![
            Entry {
                path: "src/c.rs".into(),
                reason: "Checks that missing decisions return no state.".into(),
                notes: Vec::new(),
            },
            Entry {
                path: "src/b.rs".into(),
                reason: "Reads the decision stage before starting an agent run.".into(),
                notes: vec![Note {
                    line: 12,
                    text: "Skips the database read when no decision is selected.".into(),
                }],
            },
            Entry {
                path: "docs/a.md".into(),
                reason: "Explains when an agent run must refresh its decision state.".into(),
                notes: Vec::new(),
            },
        ];
        let ordered = with_pinned_first(model, &pinned);
        assert_eq!(
            ordered.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
            vec!["src/b.rs", "docs/a.md", "src/c.rs"]
        );
        assert_eq!(
            ordered[0].reason,
            "Reads the decision stage before starting an agent run."
        );
        assert_eq!(ordered[0].notes[0].line, 12);
        assert_eq!(
            ordered[1].reason,
            "Explains when an agent run must refresh its decision state."
        );
    }

    #[test]
    fn a_pinned_file_missing_from_the_reply_has_no_fabricated_explanation() {
        let pinned =
            order_from_description("**Review order:** `a.rs` (`read_state`).", &["a.rs".into()]);
        let ordered = with_pinned_first(Vec::new(), &pinned);
        assert_eq!(ordered[0].path, "a.rs");
        assert!(ordered[0].reason.is_empty());
    }
}
