// Headless tests for the choice of review backend.

import { test } from "node:test";
import assert from "node:assert/strict";

import { makeBackend } from "../backend";
import { Handoff } from "../handoff";

const local: Handoff = {
  schema: 1,
  iid: 0,
  title: "my-work",
  source_branch: "my-work",
  target_branch: "main",
  web_url: "",
  forge: "github",
  local: true,
};

test("a local branch reads as an empty review and asks no host", async () => {
  // A GitHub change with no page would be refused; a local branch is not one.
  const backend = makeBackend("/nowhere", local, "/nowhere/handoff.json");
  assert.deepEqual(await backend.fetchThreads(), { onLines: [], onChange: [] });
  assert.deepEqual(await backend.fetchApprovals(), { approvedBy: [], userHasApproved: false });
  assert.equal(await backend.fetchReviewerState(), "unreviewed");
  assert.deepEqual(await backend.fetchRelatedIssues(), []);
  assert.deepEqual(await backend.imageUploads(), []);
});

test("a local branch has nowhere to post a comment or a verdict", async () => {
  const backend = makeBackend("/nowhere", local, "/nowhere/handoff.json");
  await assert.rejects(backend.startThread("hello"), /local branch/);
  await assert.rejects(backend.setApproval(true), /local branch/);
});
