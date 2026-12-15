// Downloads a throwaway VS Code, builds a fixture review, and runs the
// integration suite inside the real editor. The suite (suite/index.js)
// activates the extension and asserts the review opened.

import * as path from "path";
import * as os from "os";
import * as fs from "fs";
import { execFileSync } from "child_process";
import { runTests } from "@vscode/test-electron";

function git(cwd: string, args: string[]): void {
  execFileSync("git", args, { cwd, stdio: "ignore" });
}

/** The reading order and note the fake `claude` gives; the suite expects
 *  them. Git lists `added.txt` first, so this order is the model's. */
const FAKE_ORDER = `[{"path": "base.txt", "reason": "Changes the base line."}, {"path": "added.txt", "reason": "Adds a file."}]`;
const FAKE_NOTES = `[{"path": "base.txt", "notes": [{"line": 1, "note": "The base line changes here."}]}]`;
/** The note it gives when it is asked for the notes of some files only:
 *  the diff changed under a guide, and the other files keep their notes. */
const FAKE_NOTES_AGAIN = `[{"path": "base.txt", "notes": [{"line": 1, "note": "The base line changes again here."}]}]`;

/** A `claude` that answers as Claude Code writes `stream-json`, so the
 *  editor makes a reading order and no model is asked. Returns its directory. */
function makeFakeClaude(dir: string): string {
  const bin = path.join(dir, "bin");
  fs.mkdirSync(bin);
  const line = (text: string) =>
    `echo '${JSON.stringify({ type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text } } })}'`;
  const end = `echo '${JSON.stringify({ type: "result", is_error: false, result: "", stop_reason: "end_turn" })}'`;
  const script = [
    "#!/bin/sh",
    "prompt=$(cat)",
    `if printf '%s' "$prompt" | grep -q 'read a diff in the best order'; then`,
    line(FAKE_ORDER),
    `elif printf '%s' "$prompt" | grep -q 'these files only'; then`,
    line(FAKE_NOTES_AGAIN),
    "else",
    line(FAKE_NOTES),
    "fi",
    end,
    "",
  ].join("\n");
  fs.writeFileSync(path.join(bin, "claude"), script, { mode: 0o755 });
  return bin;
}

/** A clone with an `origin`, a base commit on `main`, and a `feature`
 *  branch (checked out) that adds and changes a file. Returns the clone,
 *  the hand-off file the CLI shape would write, and the fake `claude`'s
 *  directory. */
function makeFixture(): { repo: string; handoff: string; fakeClaude: string } {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "cw-int-"));
  const remote = path.join(dir, "remote.git");
  const repo = path.join(dir, "clone");
  fs.mkdirSync(remote);
  git(remote, ["init", "-q", "--bare", "-b", "main"]);
  fs.mkdirSync(repo);
  git(repo, ["init", "-q", "-b", "main"]);
  git(repo, ["config", "user.email", "t@example.com"]);
  git(repo, ["config", "user.name", "Test"]);
  fs.writeFileSync(path.join(repo, "base.txt"), "base\n");
  git(repo, ["add", "."]);
  git(repo, ["commit", "-q", "-m", "base"]);
  git(repo, ["checkout", "-q", "-b", "feature"]);
  fs.writeFileSync(path.join(repo, "added.txt"), "new\n");
  fs.writeFileSync(path.join(repo, "base.txt"), "base changed\n");
  git(repo, ["add", "."]);
  git(repo, ["commit", "-q", "-m", "feature work"]);
  git(repo, ["remote", "add", "origin", remote]);
  git(repo, ["push", "-q", "origin", "main", "feature"]);

  const handoff = path.join(dir, "handoff.json");
  fs.writeFileSync(
    handoff,
    JSON.stringify({
      schema: 2,
      iid: 42,
      title: "A change",
      description: "A test review.",
      forge: "gitlab",
      source_branch: "feature",
      target_branch: "main",
      web_url: "https://example.com/x/-/merge_requests/42",
    }),
  );
  return { repo, handoff, fakeClaude: makeFakeClaude(dir) };
}

async function main(): Promise<void> {
  const extensionDevelopmentPath = path.resolve(__dirname, "../..");
  const extensionTestsPath = path.resolve(__dirname, "./suite/index");
  // CW_E2E_REPO and CW_E2E_HANDOFF point the test at a real clone and the
  // hand-off the CLI wrote, so the same assertions run against a live PR.
  const { repo, handoff, fakeClaude } =
    process.env.CW_E2E_REPO && process.env.CW_E2E_HANDOFF
      ? { repo: process.env.CW_E2E_REPO, handoff: process.env.CW_E2E_HANDOFF, fakeClaude: undefined }
      : makeFixture();
  // With the fixture, the fake `claude` is first on the PATH and no key is
  // set, so it is the only way to a model. The editor does not start with
  // another HOME, so on macOS the guide is cached in the user's own cache.
  const fakeModel = fakeClaude
    ? {
        CW_TEST_FAKE_CLAUDE: "1",
        PATH: `${fakeClaude}${path.delimiter}${process.env.PATH ?? ""}`,
        XDG_CACHE_HOME: path.join(path.dirname(fakeClaude), "cache"),
        ANTHROPIC_API_KEY: "",
      }
    : {};
  try {
    await runTests({
      // CW_VSCODE_EXEC runs the test host on another VS Code build (e.g. Cursor).
      ...(process.env.CW_VSCODE_EXEC ? { vscodeExecutablePath: process.env.CW_VSCODE_EXEC } : {}),
      extensionDevelopmentPath,
      extensionTestsPath,
      // Open the clone as the workspace; disable other installed extensions
      // so the test runs against this source, not the installed build.
      // --no-sandbox is needed on Linux CI, where an AppImage-extracted
      // editor has no SUID sandbox helper (set CW_NO_SANDBOX there).
      // --force-disable-user-env keeps the environment given here: without
      // it the editor reads the login shell's, and its PATH would put a
      // real `claude` before the fake one.
      launchArgs: [
        repo,
        "--disable-extensions",
        "--force-disable-user-env",
        ...(process.env.CW_NO_SANDBOX ? ["--no-sandbox"] : []),
      ],
      extensionTestsEnv: { CW_TEST_HANDOFF: handoff, ...fakeModel },
    });
  } catch (error) {
    console.error("integration tests failed:", error);
    process.exit(1);
  }
}

void main();
