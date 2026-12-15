// The review logic that does not touch the VS Code API, kept apart so it
// can be tested headlessly. The glue that opens diffs and webviews lives in
// extension.ts; the Git-extension wrapper in git.ts.

import { execFile } from "child_process";
import * as nodePath from "path";
import { promisify } from "util";
import { OrderedFile } from "./handoff";

const run = promisify(execFile);

export interface ReviewLaunch {
  /** Path to the hand-off JSON. */
  mr: string;
  /** The clone the change belongs to. */
  repo?: string;
  /** What to diff against. Falls back to the target branch. */
  base?: string;
  /** A file to write once the review is picked up, so the CLI knows the
   *  launch reached the extension. */
  ack?: string;
}

export type FileChange = "A" | "D" | "M";

/** Reads a `scheme://.../review?repo=&base=&mr=` URL into a launch. Throws
 *  with a clear message when the action is not `review` or `mr` is missing. */
export function parseReviewUri(path: string, query: string): ReviewLaunch {
  const action = path.replace(/^\/+/, "");
  if (action !== "review") {
    throw new Error(`unknown changewalk action: ${path || "(none)"}`);
  }
  const params = new URLSearchParams(query);
  const mr = params.get("mr");
  if (!mr) {
    throw new Error("the review URL has no mr= hand-off file");
  }
  return {
    mr,
    repo: params.get("repo") ?? undefined,
    base: params.get("base") ?? undefined,
    ack: params.get("ack") ?? undefined,
  };
}

/** Whether `file` is an acknowledgement the CLI could have asked for: an
 *  absolute `ack-…` file in a `changewalk` directory. A URL can come from
 *  anywhere, so it must not name any other file to write. */
export function ackFileIsSafe(file: string): boolean {
  return (
    nodePath.isAbsolute(file) &&
    nodePath.basename(nodePath.dirname(file)) === "changewalk" &&
    /^ack-[\w-]+$/.test(nodePath.basename(file)) &&
    nodePath.normalize(file) === file
  );
}

/** What to diff the change against when the launch did not say. */
export function fallbackBase(targetBranch: string): string {
  return `origin/${targetBranch}`;
}

/** Puts the files the reading order names first, in that order, then any the
 *  order did not mention, in git's order. Absent order: git's order. */
export function order(files: string[], reading: OrderedFile[] | undefined): string[] {
  if (!reading || reading.length === 0) {
    return files;
  }
  const present = new Set(files);
  const ordered = reading.map((entry) => entry.path).filter((file) => present.has(file));
  const seen = new Set(ordered);
  return [...ordered, ...files.filter((file) => !seen.has(file))];
}

/** File names are NUL-separated so spaces, tabs and newlines survive. */
export async function changedFiles(repo: string, baseSha: string, includeUntracked: boolean): Promise<Map<string, FileChange>> {
  const options = { cwd: repo, maxBuffer: 16 * 1024 * 1024 };
  const { stdout } = await run("git", ["diff", "--name-status", "-z", "--no-renames", baseSha, "--"], options);
  const fields = stdout.split("\0");
  const files = new Map<string, FileChange>();
  for (let i = 0; i + 1 < fields.length; i += 2) {
    const status = fields[i];
    files.set(fields[i + 1], status === "A" || status === "D" ? status : "M");
  }
  if (includeUntracked) {
    const untracked = await run("git", ["ls-files", "--others", "--exclude-standard", "-z"], options);
    for (const file of untracked.stdout.split("\0").filter(Boolean)) {
      files.set(file, files.get(file) === "D" ? "M" : "A");
    }
  }
  return files;
}

/** The commit `base` resolves to, so the diff pins a sha rather than a ref
 *  that may move while the review is open. */
export async function resolveBase(repo: string, base: string): Promise<string> {
  const mergeBase = await run("git", ["merge-base", base, "HEAD"], { cwd: repo }).catch(() => undefined);
  if (mergeBase && mergeBase.stdout.trim()) {
    return mergeBase.stdout.trim();
  }
  const { stdout } = await run("git", ["rev-parse", base], { cwd: repo });
  return stdout.trim();
}

/** What a branch opened with no CLI is diffed against: the branch the
 *  origin's HEAD names, else the first usual name git knows. */
export async function defaultBase(repo: string): Promise<string> {
  const git = (args: string[]) => run("git", args, { cwd: repo }).then((out) => out.stdout.trim());
  const head = await git(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]).catch(() => "");
  if (head) {
    return head;
  }
  for (const candidate of ["origin/main", "origin/master", "main", "master"]) {
    if (await git(["rev-parse", "--verify", "--quiet", `${candidate}^{commit}`]).catch(() => "")) {
      return candidate;
    }
  }
  throw new Error("could not tell which branch to diff against; none of origin/HEAD, main or master is known to git");
}

/** The branch checked out in `repo`; `HEAD` when it is on no branch. */
export async function currentBranch(repo: string): Promise<string> {
  const { stdout } = await run("git", ["rev-parse", "--abbrev-ref", "HEAD"], { cwd: repo });
  return stdout.trim();
}

/** Calls `run` when changes have stopped: `quietMs` after the last one, and
 *  at the latest `latestMs` after the first, so that changes which never
 *  stop are still seen. Runs never overlap: a change during a run waits for
 *  its end, then counts as a first change.
 *
 *    changed … changed ── quiet ──► run ──► (changed meanwhile? count anew) */
export class Refresher {
  private timer: NodeJS.Timeout | undefined;
  /** When the first change not yet run for came; 0 when there is none. */
  private first = 0;
  private running = false;
  private changedWhileRunning = false;
  private disposed = false;

  constructor(
    private readonly quietMs: number,
    private readonly latestMs: number,
    private readonly run: () => Promise<void>,
  ) {}

  changed(): void {
    if (this.disposed) {
      return;
    }
    if (this.running) {
      this.changedWhileRunning = true;
      return;
    }
    const now = Date.now();
    this.first ||= now;
    clearTimeout(this.timer);
    const wait = Math.min(this.quietMs, this.first + this.latestMs - now);
    this.timer = setTimeout(() => void this.fire(), Math.max(wait, 0));
  }

  dispose(): void {
    this.disposed = true;
    clearTimeout(this.timer);
  }

  private async fire(): Promise<void> {
    this.first = 0;
    this.running = true;
    try {
      await this.run();
    } catch {
      // A failed run changes nothing; the next change runs again.
    } finally {
      this.running = false;
      if (this.changedWhileRunning) {
        this.changedWhileRunning = false;
        this.changed();
      }
    }
  }
}
