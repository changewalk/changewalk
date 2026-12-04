//! The hand-off file: the change the CLI hands an editor, with the version
//! of its shape, the binary to call back, and the review. Written at launch
//! and read back by every engine subcommand.

use super::{Code, Failure};
use crate::forge::MergeRequest;
use anyhow::Result;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The hand-off's version. A breaking change to the hand-off or to the
/// subcommands' JSON bumps it; editors refuse a schema they do not know.
pub const SCHEMA: u64 = 1;

/// The hand-off as JSON: the change's own fields, then `schema`, `cli`,
/// and `review` (null when there is none).
pub fn to_value(merge_request: &MergeRequest, review: Option<Value>) -> Result<Value> {
    let mut value = serde_json::to_value(merge_request)?;
    if let Some(object) = value.as_object_mut() {
        object.insert("schema".into(), json!(SCHEMA));
        object.insert("cli".into(), json!(cli_path()));
        object.insert("review".into(), review.unwrap_or(Value::Null));
    }
    Ok(value)
}

/// This binary's absolute path, for editors: an app started from the Dock
/// does not get the shell's PATH, so `changewalk` alone may not be found.
fn cli_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    Some(std::fs::canonicalize(&exe).unwrap_or(exe))
}

/// A hand-off read back.
pub struct Handoff {
    pub merge_request: MergeRequest,
}

impl Handoff {
    /// Reads `file`, refusing a schema this binary does not know. `repo`,
    /// when given, replaces the clone the hand-off names.
    pub fn read(file: &Path, repo: Option<&Path>) -> Result<Self> {
        let text = std::fs::read_to_string(file).map_err(|error| {
            Failure::new(
                Code::Handoff,
                format!("reading the hand-off {}: {error}", file.display()),
            )
            .hint("Open the review again from the changewalk CLI.")
        })?;
        Self::parse(&text, repo)
    }

    fn parse(text: &str, repo: Option<&Path>) -> Result<Self> {
        let value: Value = serde_json::from_str(text).map_err(|error| {
            Failure::new(Code::Handoff, format!("the hand-off is not JSON: {error}"))
        })?;
        check_schema(&value)?;
        let mut merge_request: MergeRequest = serde_json::from_value(value).map_err(|error| {
            Failure::new(
                Code::Handoff,
                format!("the hand-off is not a change: {error}"),
            )
        })?;
        if let Some(repo) = repo {
            merge_request.repo = repo.to_path_buf();
        }
        Ok(Self { merge_request })
    }

    /// The scheme and host the change's page is on, such as
    /// `https://gitlab.example`, and the path after it.
    pub fn web_parts(&self) -> Option<(String, Vec<String>)> {
        let url = &self.merge_request.web_url;
        let (scheme, rest) = url.split_once("://")?;
        let mut parts = rest.split('/');
        let host = parts.next().filter(|host| !host.is_empty())?;
        let path = parts
            .filter(|part| !part.is_empty())
            .map(str::to_string)
            .collect();
        Some((format!("{scheme}://{host}"), path))
    }
}

fn check_schema(value: &Value) -> Result<()> {
    match value.get("schema").and_then(Value::as_u64) {
        Some(SCHEMA) => Ok(()),
        None => Err(Failure::new(
            Code::Schema,
            "this hand-off has no schema; an older changewalk wrote it",
        )
        .hint("Open the review again from the changewalk CLI.")
        .into()),
        Some(other) => Err(Failure::new(
            Code::Schema,
            format!("this hand-off uses schema {other}; this changewalk reads schema {SCHEMA}"),
        )
        .hint("Update changewalk, then open the review again.")
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code_of(error: &anyhow::Error) -> Code {
        error.downcast_ref::<Failure>().map(|f| f.code).unwrap()
    }

    #[test]
    fn a_hand_off_round_trips_with_its_schema_cli_and_review() {
        let merge_request = MergeRequest {
            iid: 42,
            title: "A change".into(),
            source_branch: "feature".into(),
            target_branch: "main".into(),
            web_url: "https://gitlab.example/group/sub/project/-/merge_requests/42".into(),
            ..MergeRequest::default()
        };
        let value = to_value(&merge_request, None).unwrap();
        assert_eq!(value["schema"], json!(1));
        assert!(
            value["cli"]
                .as_str()
                .is_some_and(|cli| Path::new(cli).is_absolute())
        );
        assert_eq!(value["review"], Value::Null);

        let read = Handoff::parse(&value.to_string(), Some(Path::new("/clone"))).unwrap();
        assert_eq!(read.merge_request.iid, 42);
        assert_eq!(read.merge_request.repo, PathBuf::from("/clone"));
        assert_eq!(
            read.web_parts(),
            Some((
                "https://gitlab.example".to_string(),
                ["group", "sub", "project", "-", "merge_requests", "42"]
                    .map(String::from)
                    .to_vec()
            ))
        );
    }

    #[test]
    fn a_schema_it_does_not_know_is_refused_with_which_side_to_update() {
        let old = Handoff::parse(r#"{"iid": 1}"#, None).err().unwrap();
        assert_eq!(code_of(&old), Code::Schema);
        assert!(old.to_string().contains("older changewalk"), "{old}");

        let new = Handoff::parse(r#"{"schema": 2, "iid": 1}"#, None)
            .err()
            .unwrap();
        assert_eq!(code_of(&new), Code::Schema);
        assert!(new.to_string().contains("schema 2"), "{new}");

        let junk = Handoff::parse("not json", None).err().unwrap();
        assert_eq!(code_of(&junk), Code::Handoff);
    }
}
