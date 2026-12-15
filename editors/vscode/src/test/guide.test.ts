// The guide end to end: the real crate (as WebAssembly), real git, and a
// fake `claude` first on the PATH that writes `stream-json` as Claude Code
// does, so no model is asked.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { Guide, Shown, makeGuide } from "../guide";

let scratch: string;
let clone: string;
const saved = { ...process.env };

function git(args: string[]): string {
  return execFileSync("git", args, { cwd: clone, encoding: "utf8" }).trim();
}

/** A fake `claude` that runs `script` with the prompt on stdin. */
function claude(script: string): void {
  const file = join(scratch, "bin", "claude");
  writeFileSync(file, `#!/bin/sh\n${script}\n`);
  chmodSync(file, 0o755);
}

/** `claude`'s stream-json line for one piece of text. */
function delta(text: string): string {
  const line = { type: "stream_event", event: { type: "content_block_delta", delta: { type: "text_delta", text } } };
  return `echo '${JSON.stringify(line)}'`;
}

function result(text: string): string {
  return `echo '${JSON.stringify({ type: "result", is_error: false, result: text, stop_reason: "end_turn" })}'`;
}

function paths(guide: Guide | undefined): string[] {
  return (guide?.order ?? []).map((entry) => entry.path);
}

before(() => {
  scratch = realpathSync(mkdtempSync(join(tmpdir(), "changewalk-guide-")));
  mkdirSync(join(scratch, "bin"));
  clone = join(scratch, "clone");
  mkdirSync(clone);
  git(["init", "-q", "-b", "main"]);
  git(["config", "user.email", "t@example.com"]);
  git(["config", "user.name", "Test"]);
  writeFileSync(join(clone, "base.txt"), "base\n");
  git(["add", "."]);
  git(["commit", "-q", "-m", "base"]);
  git(["checkout", "-q", "-b", "feature"]);
  writeFileSync(join(clone, "a.rs"), "fn a() {}\n");
  writeFileSync(join(clone, "b.rs"), "fn b() {}\n");
  git(["add", "."]);
  git(["commit", "-q", "-m", "work"]);
  // The target branch moves on; its work is not part of the change.
  git(["checkout", "-q", "main"]);
  writeFileSync(join(clone, "unrelated.rs"), "fn unrelated() {}\n");
  git(["add", "."]);
  git(["commit", "-q", "-m", "main advanced"]);
  git(["checkout", "-q", "feature"]);

  // Only the fake `claude` reaches a model, and the cache is in the scratch.
  process.env.PATH = `${join(scratch, "bin")}:/usr/bin:/bin`;
  process.env.HOME = scratch;
  for (const name of ["ANTHROPIC_API_KEY", "XDG_CACHE_HOME", "CHANGEWALK_MODEL", "CHANGEWALK_ORDER_MODEL", "CHANGEWALK_NOTES_MODEL"]) {
    delete process.env[name];
  }
});

after(() => {
  process.env = saved;
  rmSync(scratch, { recursive: true, force: true });
});

test("the order is shown first, then each file's notes, and the guide is cached", async () => {
  // The order prompt and the notes prompt open differently.
  const order = `[{"path": "a.rs", "reason": "Returns the current decision stage."}, {"path": "b.rs", "reason": "Reads the decision stage before starting a run."}]`;
  const notesA = `[{"path": "a.rs", "notes": [{"line": 1, "note": "A"}]},`;
  const notesB = ` {"path": "b.rs", "notes": [{"line": 1, "note": "B"}]}]`;
  claude(
    [
      `prompt=$(cat)`,
      `if printf '%s' "$prompt" | grep -q 'unrelated.rs'; then exit 1; fi`,
      `if printf '%s' "$prompt" | grep -q 'read a diff in the best order'; then`,
      delta(order),
      result(order),
      `else`,
      delta(notesA),
      delta(notesB),
      result(notesA + notesB),
      `fi`,
    ].join("\n"),
  );
  const request = {
    repo: clone,
    base: "main",
    untracked: false,
    title: "Work",
    description: "**Review order:** `b.rs` (`read_state`) → `a.rs` (when a run reads again) → `missing.py` (metadata on each call).",
  };

  const shown: Shown[] = [];
  const { guide, warning } = await makeGuide(request, (step) => shown.push(step));
  assert.equal(warning, undefined);
  // The description's order wins; the reasons are the model's own.
  assert.deepEqual(paths(shown[0] as Guide), ["b.rs", "a.rs"]);
  assert.equal((shown[0] as Guide).order[0].reason, "Reads the decision stage before starting a run.");
  assert.deepEqual(shown.slice(1), [
    { notes: { path: "a.rs", notes: [{ line: 1, text: "A" }] } },
    { notes: { path: "b.rs", notes: [{ line: 1, text: "B" }] } },
  ]);
  assert.deepEqual(paths(guide), ["b.rs", "a.rs"]);
  assert.equal(guide?.guide_version, 1);
  assert.deepEqual(guide?.order[1].notes, [{ line: 1, text: "A" }]);

  // Now cached, where the CLI's `--reset-cache` clears it: no model is
  // needed, and nothing is shown but the whole guide.
  const cache = join(scratch, process.platform === "darwin" ? "Library/Caches" : ".cache", "changewalk", "review");
  // Beside it is the last guide of the review, for when the diff changes.
  assert.deepEqual(readdirSync(cache).map((name) => name.split("-")[0]).sort(), ["guide", "last"]);
  claude("exit 1");
  const again: Shown[] = [];
  const cached = await makeGuide(request, (step) => again.push(step));
  assert.deepEqual(cached.guide, guide);
  assert.deepEqual(again, []);
});

test("work that is not committed yet is part of the diff, and a failure says why", async () => {
  writeFileSync(join(clone, "new file.rs"), "fn new() {}\n");
  claude(
    [
      `prompt=$(cat)`,
      `if printf '%s' "$prompt" | grep -q '### new file.rs (added, +1 -0)'; then`,
      result(`[{"path": "new file.rs", "reason": "Adds a function."}]`),
      `else exit 1; fi`,
    ].join("\n"),
  );
  // No title and no description: the editor opened the branch itself.
  const { guide } = await makeGuide({ repo: clone, base: "main", untracked: true }, () => undefined);
  assert.deepEqual(paths(guide), ["new file.rs"]);

  claude(`cat > /dev/null\necho "error: unknown option '--tools'" >&2\nexit 1`);
  writeFileSync(join(clone, "new file.rs"), "fn newer() {}\n");
  await assert.rejects(
    makeGuide({ repo: clone, base: "main", untracked: true }, () => undefined),
    /unknown option '--tools'.*claude update/,
  );
  await assert.rejects(makeGuide({ repo: clone, base: "no-such-branch", untracked: false }, () => undefined), /git does not know no-such-branch/);
});

test("a diff that changed keeps the notes of its other files, and one that did not asks nothing", async () => {
  const request = { repo: clone, base: "main", untracked: false, title: "Retry" };
  const order = `[{"path": "a.rs", "reason": "Defines the helper."}, {"path": "b.rs", "reason": "Retries once."}]`;
  const notes = (b: string) => `[{"path": "a.rs", "notes": [{"line": 1, "note": "From a."}]}, {"path": "b.rs", "notes": [{"line": 1, "note": "${b}"}]}]`;
  const ordering = `printf '%s' "$prompt" | grep -q 'read a diff in the best order'`;
  claude([`prompt=$(cat)`, `if ${ordering}; then`, result(order), `else`, result(notes("Once.")), `fi`].join("\n"));
  const first = await makeGuide(request, () => undefined);
  assert.deepEqual(first.guide?.order[1].notes, [{ line: 1, text: "Once." }]);
  assert.match(first.diff, /^guide-[0-9a-f]{32}\.json$/);

  // The editor shows that guide, and the diff is the same: nothing is made.
  claude("exit 1");
  assert.deepEqual(await makeGuide({ ...request, shown: first.diff }, () => undefined), { guide: undefined, warning: undefined, diff: first.diff });

  // `b.rs` changes. The order is asked of the whole diff; notes are asked
  // for `b.rs` only, and those the model writes for `a.rs` are not taken.
  writeFileSync(join(clone, "b.rs"), "fn b() { retry() }\n");
  claude(
    [
      `prompt=$(cat)`,
      `if ${ordering}; then`,
      `if printf '%s' "$prompt" | grep -q 'these files only'; then exit 1; fi`,
      result(order.replace("Retries once.", "Retries twice.").replace("Defines the helper.", "Other words.")),
      `else`,
      `printf '%s' "$prompt" | grep -q 'fn a() {}' || exit 1`,
      `printf '%s' "$prompt" | tail -n 2 | grep -q 'these files only' || exit 1`,
      `[ "$(printf '%s' "$prompt" | tail -n 1)" = "- b.rs" ] || exit 1`,
      result(notes("Twice.").replace("From a.", "Again.")),
      `fi`,
    ].join("\n"),
  );
  const shown: Shown[] = [];
  const second = await makeGuide({ ...request, shown: first.diff }, (step) => shown.push(step));
  assert.equal(second.warning, undefined);
  assert.notEqual(second.diff, first.diff);
  assert.deepEqual(second.guide?.order, [
    { path: "a.rs", reason: "Defines the helper.", notes: [{ line: 1, text: "From a." }] },
    { path: "b.rs", reason: "Retries twice.", notes: [{ line: 1, text: "Twice." }] },
  ]);
  // The order comes with the kept notes on it; then the new notes.
  assert.deepEqual((shown[0] as Guide).order[0].notes, [{ line: 1, text: "From a." }]);
  assert.deepEqual(shown.slice(1), [{ notes: { path: "b.rs", notes: [{ line: 1, text: "Twice." }] } }]);
});
