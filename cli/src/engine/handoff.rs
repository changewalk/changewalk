//! The hand-off file: the change the CLI hands an editor, with the version
//! of its shape, the binary to call back, and the review. Written at launch
//! and read back by every engine subcommand.

use super::{Code, Failure};
use crate::forge::{Forge, MergeRequest, Project};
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

    pub fn project(&self) -> Result<Project> {
        let change = &self.merge_request;
        let project = Project::discover(&change.repo, change.forge)?;
        let route = match project.forge {
            Forge::Github => "pull",
            Forge::Gitlab => "-/merge_requests",
        };
        let expected = format!(
            "https://{}/{}/{route}/{}",
            project.host, project.path, change.iid
        );
        if project.forge != change.forge || !change.web_url.eq_ignore_ascii_case(&expected) {
            return Err(Failure::new(
                Code::Handoff,
                "the review URL does not match the clone's origin and change number",
            )
            .into());
        }
        Ok(project)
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

    /// The engine talks to the clone's origin, and only for that change.
    #[test]
    fn a_web_url_off_the_clones_origin_is_refused() {
        let repo = std::env::temp_dir().join(format!("changewalk-handoff-{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap()
        };
        git(&["init", "-q"]);
        git(&[
            "remote",
            "add",
            "origin",
            "git@gitlab.example:group/project.git",
        ]);
        let handoff = |web_url: &str, iid| Handoff {
            merge_request: MergeRequest {
                iid,
                forge: Forge::Gitlab,
                repo: repo.clone(),
                web_url: web_url.into(),
                ..MergeRequest::default()
            },
        };
        let page = "https://gitlab.example/group/project/-/merge_requests/7";
        assert_eq!(handoff(page, 7).project().unwrap().host, "gitlab.example");
        for (web_url, iid) in [
            ("https://evil.example/group/project/-/merge_requests/7", 7),
            ("https://gitlab.example/other/project/-/merge_requests/7", 7),
            (page, 8),
        ] {
            let error = handoff(web_url, iid).project().unwrap_err();
            assert_eq!(code_of(&error), Code::Handoff, "{web_url}");
        }
        std::fs::remove_dir_all(&repo).ok();
    }
}
