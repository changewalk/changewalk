//! The git commands that read a diff, and how their output is read. The
//! editor runs them; nothing here starts a process.

/// One run of git in the clone.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GitCommand {
    pub args: Vec<String>,
    /// The exit codes that mean the command worked.
    pub ok_codes: &'static [i32],
}

fn command(args: &[&str], ok_codes: &'static [i32]) -> GitCommand {
    GitCommand {
        args: args.iter().map(|arg| arg.to_string()).collect(),
        ok_codes,
    }
}

/// The commands that give the commit `base` stands for, to try in turn: the
/// merge base with the checkout, as the editors diff from it, so that later
/// work on the target branch stays out of the guide; else `base` itself.
pub(crate) fn base_commands(base: &str) -> [GitCommand; 2] {
    [
        command(&["merge-base", base, "HEAD"], &[0]),
        command(
            &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
            &[0],
        ),
    ]
}

/// Lists the files that differ between `base` and the working tree.
pub(crate) fn list_command(base: &str) -> GitCommand {
    command(
        &["diff", "--name-status", "-z", "--no-renames", base, "--"],
        &[0],
    )
}

/// Lists the files git does not track yet.
pub(crate) fn untracked_command() -> GitCommand {
    command(&["ls-files", "--others", "--exclude-standard", "-z"], &[0])
}

/// One changed file as git lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Listed {
    /// Git's status letter; `?` for a file it does not track.
    pub status: String,
    pub path: String,
}

/// The files of the two listings. Names are NUL-separated, so spaces and
/// newlines in them survive.
pub(crate) fn listed(tracked: &str, untracked: Option<&str>) -> Vec<Listed> {
    let mut files = Vec::new();
    let mut fields = tracked.split_terminator('\0');
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        files.push(Listed {
            status: status.to_string(),
            path: path.to_string(),
        });
    }
    for path in untracked.unwrap_or_default().split_terminator('\0') {
        // A nested clone is listed as a directory, which has no lines.
        if path.ends_with('/') {
            continue;
        }
        files.retain(|file| file.path != path);
        files.push(Listed {
            status: "?".to_string(),
            path: path.to_string(),
        });
    }
    files
}

/// The changed lines of one file, with no context lines.
pub(crate) fn patch_command(base: &str, file: &Listed) -> GitCommand {
    if file.status == "?" {
        // `--no-index` exits 1 when the two sides differ.
        return command(
            &[
                "diff",
                "--no-index",
                "--no-ext-diff",
                "-U0",
                "--",
                "/dev/null",
                &file.path,
            ],
            &[0, 1],
        );
    }
    command(
        &[
            "--literal-pathspecs",
            "diff",
            "--no-ext-diff",
            "-U0",
            base,
            "--",
            &file.path,
        ],
        &[0],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_keep_odd_names_and_an_untracked_file_is_listed_once() {
        let files = listed(
            "M\0src/a b.rs\0D\0gone.rs\0D\0kept.rs\0",
            Some("new\nfile.rs\0nested/\0kept.rs\0"),
        );
        let seen: Vec<_> = files
            .iter()
            .map(|file| (file.status.as_str(), file.path.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("M", "src/a b.rs"),
                ("D", "gone.rs"),
                ("?", "new\nfile.rs"),
                ("?", "kept.rs"),
            ]
        );
        assert_eq!(patch_command("abc", &files[2]).ok_codes, [0, 1]);
        assert!(
            patch_command("abc", &files[0])
                .args
                .contains(&"abc".to_string())
        );
    }
}
