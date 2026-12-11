// The hand-off the CLI writes before it launches the editor: the change in
// GitLab's shape (see the Rust `MergeRequest` in `cli/src/forge.rs`), the
// hand-off's `schema`, and the `cli` to call back. See docs/design/engine.md.
// Only the fields the extension reads are declared. The reading order is not
// in it: the extension makes that itself (guide.ts).

import { promises as fs } from "fs";

export type Forge = "gitlab" | "github";

export interface Author {
  name: string;
  username?: string;
}

/** A note the model left on one line of a file. */
export interface ReviewNote {
  /** Line in the new (right) side of the file, 1-based. */
  line: number;
  text: string;
}

/** One changed file, in the order the review should read it. */
export interface OrderedFile {
  path: string;
  /** Why the file is placed here, one short sentence. */
  reason?: string;
  notes?: ReviewNote[];
}

export interface DiffRefs {
  base_sha: string;
  head_sha: string;
  start_sha: string;
}

/** The hand-off schemas this extension reads. Schema 1 also carried a
 *  `review` the CLI made; it is not read. */
export const KNOWN_SCHEMAS = [1, 2];

export interface Handoff {
  /** The hand-off's version; see `checkSchema`. */
  schema: number;
  /** The changewalk binary that wrote the hand-off, as an absolute path:
   *  an editor started from the Dock does not get the shell's PATH. */
  cli?: string;
  iid: number;
  title: string;
  description?: string | null;
  author?: Author | null;
  source_branch: string;
  target_branch: string;
  review_base_sha?: string;
  web_url: string;
  forge: Forge;
  /** The clone the change belongs to. */
  repo?: string;
  /** A branch of the user's own with no change on the host yet. It has no
   *  number and no page: `iid` is 0 and `web_url` is empty. */
  local?: boolean;
  additions?: number;
  deletions?: number;
  comment_count?: number;
  approved_by?: string[];
  user_has_approved?: boolean;
  /** Present on a single change; the commits the diff is between. */
  diff_refs?: DiffRefs | null;
}

/** A hand-off for a branch opened in the editor itself, with no CLI: a
 *  local branch, which is on no host. */
export function localHandoff(repo: string, branch: string, base: string): Handoff {
  return {
    schema: KNOWN_SCHEMAS[KNOWN_SCHEMAS.length - 1],
    iid: 0,
    title: branch,
    source_branch: branch,
    target_branch: base,
    web_url: "",
    forge: "gitlab",
    repo,
    local: true,
  };
}

/** `!1628` on GitLab, `#1628` on GitHub, as each host writes a number.
 *  A local branch has no number and reads `local`. */
export function changeNumber(handoff: Handoff): string {
  if (handoff.local) {
    return "local";
  }
  const prefix = handoff.forge === "github" ? "#" : "!";
  return `${prefix}${handoff.iid}`;
}

/** Why this extension cannot read a hand-off of `schema`, saying which side
 *  to update; undefined when it can. */
export function schemaProblem(schema: unknown): string | undefined {
  if (typeof schema === "number" && KNOWN_SCHEMAS.includes(schema)) {
    return undefined;
  }
  if (schema === undefined || schema === null) {
    return "This hand-off was written by an older changewalk CLI. Update the CLI, then open the review again.";
  }
  return (
    `This hand-off uses schema ${String(schema)}; this extension reads schema ${KNOWN_SCHEMAS.join(", ")}. ` +
    "Update the changewalk extension, then open the review again."
  );
}

/** Reads a hand-off, refusing one whose schema this extension does not know. */
export async function readHandoff(file: string): Promise<Handoff> {
  const text = await fs.readFile(file, "utf8");
  const raw = JSON.parse(text) as Partial<Handoff>;
  const problem = schemaProblem(raw.schema);
  if (problem) {
    throw new Error(problem);
  }
  return raw as Handoff;
}
