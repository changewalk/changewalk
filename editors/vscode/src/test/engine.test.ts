// Headless tests for the CLI client: how a reply, an error, and a missing
// binary read, and how the extension's shapes go over the wire. A fake
// `changewalk` script stands in for the binary.

import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { Engine, EngineError, runCli, uploadKeyOf } from "../engine";

let dir: string;
let cli: string;

// Answers like the real CLI: one JSON document on stdout. `post` echoes
// what it was sent, so the test can see the wire shape.
const FAKE = `#!/usr/bin/env node
const args = process.argv.slice(2);
let input = "";
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  const say = (value, code = 0) => { process.stdout.write(JSON.stringify(value)); process.exit(code); };
  switch (args[0]) {
    case "threads":
      return say({ on_lines: [{ id: "d1", path: "a.ts", start_line: 2, line: 3, old_side: false, resolved: true,
        resolvable: true, created_at: "2026-11-16T10:00:00Z", notes: [{ id: 5, author: "Ada", body: "hi", created_at: "2026-11-16T10:00:00Z" }] }],
        on_change: [] });
    case "standing":
      return say({ approved_by: ["Ada"], user_has_approved: false, reviewer_state: "requested_changes" });
    case "post":
      return say({ posted: JSON.parse(input).drafts.map((d) => ({ id: d.id + ":" + d.start_line + "-" + d.line, thread_id: "t1", note_id: 9 })), failed: [{ id: "args", error: args.join(" ") }] });
    case "approve":
      return say({ error: { code: "auth", message: "no GitLab token for gitlab.example", hint: "Run \`glab auth login\`" } }, 1);
    default:
      process.stderr.write("panicked");
      process.exit(101);
  }
});
`;

before(() => {
  dir = mkdtempSync(join(tmpdir(), "cw-engine-"));
  cli = join(dir, "changewalk");
  writeFileSync(cli, FAKE);
  chmodSync(cli, 0o755);
});

after(() => rmSync(dir, { recursive: true, force: true }));

test("threads read from the CLI's snake_case into the extension's shape", async () => {
  const { onLines, onChange } = await new Engine(cli, "/h.json", "/repo").threads();
  assert.deepEqual(onChange, []);
  assert.deepEqual(onLines[0], {
    id: "d1",
    path: "a.ts",
    startLine: 2,
    line: 3,
    oldSide: false,
    resolved: true,
    resolvable: true,
    createdAt: "2026-11-16T10:00:00Z",
    notes: [{ id: 5, author: "Ada", body: "hi", createdAt: "2026-11-16T10:00:00Z" }],
  });
});

test("approvals and standing share one call and read both halves", async () => {
  const engine = new Engine(cli, "/h.json", "/repo");
  const [approvals, state] = await Promise.all([engine.approvals(), engine.reviewerState()]);
  assert.deepEqual(approvals, { approvedBy: ["Ada"], userHasApproved: false });
  assert.equal(state, "requested_changes");
});

test("drafts go over the wire in snake_case, with the hand-off, clone and --json", async () => {
  const reply = (await new Engine(cli, "/h.json", "/repo").post([
    { id: "a", path: "a.ts", startLine: 2, line: 4, body: "why?" },
  ]));
  assert.deepEqual(reply.posted, ["a:2-4"]);
  // The fake hands back the arguments it was run with as a failure's text.
  assert.equal(reply.failed[0].error, "post --handoff /h.json --repo /repo --json");
});

test("the CLI's error JSON becomes an EngineError with its code and hint", async () => {
  const error = await new Engine(cli, "/h.json", "/repo").setApproval(true).then(
    () => undefined,
    (error: unknown) => error,
  );
  assert.ok(error instanceof EngineError);
  assert.equal(error.code, "auth");
  assert.equal(error.hint, "Run `glab auth login`");
  assert.match(error.message, /no GitLab token.*glab auth login/);
});

test("a crash, a missing binary, and no binary at all each say so", async () => {
  await assert.rejects(runCli(cli, ["nonsense"]), (error: EngineError) => error.code === "internal" && /panicked/.test(error.message));
  await assert.rejects(runCli(join(dir, "missing"), ["threads"]), (error: EngineError) => error.code === "cli_missing");
  await assert.rejects(runCli(undefined, ["threads"]), (error: EngineError) => error.code === "cli_missing");
});

test("an upload's key is read off a relative or an absolute link", () => {
  const key = "/uploads/d2e7a29c38a866c962c5cab82b22f0c9/shot.png";
  assert.equal(uploadKeyOf(key), key);
  assert.equal(uploadKeyOf(`https://gitlab.example/group/project${key}`), key);
  assert.equal(uploadKeyOf("https://example.com/image.png"), undefined);
});
