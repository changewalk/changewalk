// Headless tests for the review logic that does not touch the VS Code API.
// The editor glue (opening diffs and webviews) is covered by installing the
// extension into VS Code and Cursor; here we test the parts that decide
// what to show.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { parseReviewUri, order, changedFiles, resolveBase, fallbackBase, ackFileIsSafe, defaultBase, currentBranch, Refresher } from "../review";
import { changeNumber, localHandoff, readHandoff, schemaProblem, Handoff } from "../handoff";

test("parseReviewUri reads repo, base, and mr", () => {
  const launch = parseReviewUri("/review", "repo=%2Ftmp%2Fclone&base=origin%2Fmain&mr=%2Ftmp%2F7.json");
  assert.deepEqual(launch, { mr: "/tmp/7.json", repo: "/tmp/clone", base: "origin/main", ack: undefined });
});

test("parseReviewUri reads the ack file, which must be one the CLI could have asked for", () => {
  const launch = parseReviewUri("/review", "mr=%2Ftmp%2F7.json&ack=%2Ftmp%2Fchangewalk%2Fack-12-34");
  assert.equal(launch.ack, "/tmp/changewalk/ack-12-34");
  assert.ok(ackFileIsSafe("/tmp/changewalk/ack-12-34"));
  assert.ok(!ackFileIsSafe("/tmp/changewalk/../.zshrc"));
  assert.ok(!ackFileIsSafe("/home/me/.zshrc"));
  assert.ok(!ackFileIsSafe("/tmp/other/ack-1"));
  assert.ok(!ackFileIsSafe("changewalk/ack-1"));
});

test("parseReviewUri leaves repo and base undefined when absent", () => {
  const launch = parseReviewUri("/review", "mr=%2Ftmp%2F7.json");
  assert.equal(launch.mr, "/tmp/7.json");
  assert.equal(launch.repo, undefined);
  assert.equal(launch.base, undefined);
});

test("parseReviewUri rejects a missing mr and an unknown action", () => {
  assert.throws(() => parseReviewUri("/review", "repo=%2Ftmp"), /no mr=/);
  assert.throws(() => parseReviewUri("/clone", "mr=x"), /unknown changewalk action/);
});

test("fallbackBase diffs against the target branch on the origin", () => {
  assert.equal(fallbackBase("main"), "origin/main");
});

test("order puts the reading order first, then the rest in git order", () => {
  const reading = [{ path: "src/b.ts" }, { path: "gone.ts" }, { path: "src/a.ts" }];
  assert.deepEqual(order(["src/a.ts", "src/b.ts", "src/c.ts"], reading), [
    "src/b.ts",
    "src/a.ts",
    "src/c.ts",
  ]);
});

test("order keeps git order when there is no reading order", () => {
  assert.deepEqual(order(["a", "b"], undefined), ["a", "b"]);
  assert.deepEqual(order(["a", "b"], []), ["a", "b"]);
});

test("changeNumber uses each host's prefix", () => {
  assert.equal(changeNumber({ iid: 1628, forge: "gitlab" } as Handoff), "!1628");
  assert.equal(changeNumber({ iid: 1628, forge: "github" } as Handoff), "#1628");
});

test("changeNumber gives a local branch no number", () => {
  assert.equal(changeNumber({ iid: 0, forge: "gitlab", local: true } as Handoff), "local");
});

// --- Against a real git repo ------------------------------------------------

let repo: string;

function git(args: string[]): string {
  return execFileSync("git", args, { cwd: repo, encoding: "utf8" }).trim();
}

before(() => {
  repo = mkdtempSync(join(tmpdir(), "changewalk-review-"));
  git(["init", "-q", "-b", "main"]);
  git(["config", "user.email", "t@example.com"]);
  git(["config", "user.name", "Test"]);
  writeFileSync(join(repo, "base.txt"), "base\n");
  git(["add", "."]);
  git(["commit", "-q", "-m", "base"]);
  git(["checkout", "-q", "-b", "feature"]);
  writeFileSync(join(repo, "added.txt"), "new\n");
  writeFileSync(join(repo, "base.txt"), "base changed\n");
  git(["add", "."]);
  git(["commit", "-q", "-m", "feature work"]);
});

after(() => {
  rmSync(repo, { recursive: true, force: true });
});

test("changedFiles lists the files the branch changed, marking added ones", async () => {
  const byPath = await changedFiles(repo, "main", false);
  assert.deepEqual([...byPath.keys()].sort(), ["added.txt", "base.txt"]);
  assert.equal(byPath.get("added.txt"), "A");
  assert.equal(byPath.get("base.txt"), "M");
});

test("a local diff includes deletions and untracked files with whitespace", async () => {
  git(["rm", "-q", "base.txt"]);
  writeFileSync(join(repo, "new\tfile"), "work");
  const files = await changedFiles(repo, "main", true);
  assert.equal(files.get("base.txt"), "D");
  assert.equal(files.get("new\tfile"), "A");
});

test("resolveBase pins the merge base to a sha", async () => {
  const base = await resolveBase(repo, "main");
  assert.match(base, /^[0-9a-f]{40}$/);
  assert.equal(base, git(["rev-parse", "main"]));
});

test("a branch opened with no CLI is diffed against the default branch, as a local change", async () => {
  // No origin here, so the usual names are tried.
  assert.equal(await defaultBase(repo), "main");
  assert.equal(await currentBranch(repo), "feature");
  const handoff = localHandoff(repo, "feature", "main");
  assert.equal(changeNumber(handoff), "local");
  assert.equal(schemaProblem(handoff.schema), undefined);
});

test("readHandoff parses a hand-off file the CLI shape would write", async () => {
  const file = join(repo, "handoff.json");
  writeFileSync(
    file,
    JSON.stringify({
      schema: 2,
      cli: "/usr/local/bin/changewalk",
      iid: 42,
      title: "A change",
      forge: "gitlab",
      source_branch: "feature",
      target_branch: "main",
      web_url: "https://x",
    }),
  );
  const handoff = await readHandoff(file);
  assert.equal(handoff.iid, 42);
  assert.equal(handoff.cli, "/usr/local/bin/changewalk");
  assert.equal(changeNumber(handoff), "!42");
});

test("readHandoff refuses a schema it does not know, saying which side to update", async () => {
  // Schema 1 is the same change, with a review the extension does not read.
  assert.equal(schemaProblem(1), undefined);
  assert.equal(schemaProblem(2), undefined);
  assert.match(schemaProblem(undefined) ?? "", /older changewalk CLI/);
  assert.match(schemaProblem(3) ?? "", /schema 3.*Update the changewalk extension/);
  const file = join(repo, "old-handoff.json");
  writeFileSync(file, JSON.stringify({ iid: 42, title: "A change", forge: "gitlab" }));
  await assert.rejects(readHandoff(file), /older changewalk CLI/);
});

test("a refresh waits for the changes to stop, never overlaps, and does not wait for ever", async () => {
  const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
  let runs = 0;
  let release = (): void => undefined;
  const refresher = new Refresher(40, 100, () => {
    runs += 1;
    return new Promise<void>((resolve) => (release = resolve));
  });

  // Changes that keep coming put the run off, but not past the latest time.
  const started = Date.now();
  while (runs === 0 && Date.now() - started < 1000) {
    refresher.changed();
    await sleep(10);
  }
  assert.equal(runs, 1);
  const waited = Date.now() - started;
  assert.ok(waited >= 90 && waited < 400, `ran after ${waited} ms`);

  // A change during the run waits for its end, then for the quiet time.
  refresher.changed();
  await sleep(80);
  assert.equal(runs, 1);
  release();
  await sleep(20);
  assert.equal(runs, 1);
  await sleep(80);
  assert.equal(runs, 2);
  release();

  // One change runs once, after the quiet time.
  await sleep(10);
  refresher.changed();
  await sleep(20);
  assert.equal(runs, 2);
  await sleep(80);
  assert.equal(runs, 3);
  release();
  await sleep(10);
  refresher.changed();
  refresher.dispose();
  await sleep(80);
  assert.equal(runs, 3);
});
