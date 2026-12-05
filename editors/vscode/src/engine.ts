// The changewalk CLI as the review's engine. Every read and write of the
// host, and every model call, is a run of the binary the hand-off names:
//   <cli> <subcommand> --handoff <file> --json
// which answers with one JSON document, or `{"error": {code, message, hint}}`
// and a non-zero exit. See docs/design/engine.md.

import { spawn } from "child_process";

// ---- What the review works with, in the extension's own shape ---------------

export interface RemoteNote {
  id?: number;
  author: string;
  body: string;
  createdAt?: string;
}

/** A thread the host holds. On a line when `line` is set; otherwise it sits
 *  on the change as a whole. */
export interface RemoteThread {
  id: string;
  path?: string;
  startLine?: number;
  line?: number;
  /** Lines the change removed: the numbers count in the old file. */
  oldSide: boolean;
  resolved: boolean;
  resolvable: boolean;
  createdAt?: string;
  notes: RemoteNote[];
}

export interface Approvals {
  approvedBy: string[];
  userHasApproved: boolean;
}

export type ReviewerState = "unreviewed" | "reviewed" | "requested_changes" | "approved";

export interface RelatedIssue {
  iid: number;
  title: string;
  web_url: string;
}

/** A comment drafted on lines of the file on disk; the engine places it. */
export interface Draft {
  /** The editor's id for the draft, so it can be dropped once posted. */
  id: string;
  path: string;
  startLine: number;
  line: number;
  body: string;
}

export interface PostFailure {
  id: string;
  error: string;
}

/** A picture the host holds behind the user's login. */
export interface Upload {
  /** `/uploads/<secret>/<name>`, as the description links it. */
  key: string;
  fileName: string;
  /** A file name safe on every file system. */
  cacheName: string;
}

// ---- Running the CLI ----------------------------------------------------------

/** What the CLI said went wrong. `code` is for the extension to act on;
 *  `message` and `hint` are for people. */
export class EngineError extends Error {
  constructor(
    readonly code: string,
    message: string,
    readonly hint?: string,
  ) {
    super(hint ? `${message}. ${hint}` : message);
  }
}

/** Runs `cli args…` with `input` as JSON on stdin and returns the parsed reply,
 *  or throws the CLI's error as an EngineError. */
export function runCli(cli: string | undefined, args: string[], input?: unknown): Promise<unknown> {
  if (!cli) {
    return Promise.reject(
      new EngineError("cli_missing", "could not find changewalk", "Install changewalk on the editor’s PATH or in ~/.local/bin"),
    );
  }
  return new Promise((resolve, reject) => {
    const child = spawn(cli, [...args, "--json"], { stdio: ["pipe", "pipe", "pipe"] });
    const out: Buffer[] = [];
    const err: Buffer[] = [];
    child.stdout.on("data", (chunk: Buffer) => out.push(chunk));
    child.stderr.on("data", (chunk: Buffer) => err.push(chunk));
    child.on("error", (error) =>
      reject(new EngineError("cli_missing", `could not run ${cli}: ${error.message}`, "Reinstall changewalk, then open the review again")),
    );
    child.on("close", (code) => {
      const text = Buffer.concat(out).toString("utf8").trim();
      let reply: unknown;
      try {
        reply = text ? JSON.parse(text) : undefined;
      } catch {
        reply = undefined;
      }
      const error = (reply as { error?: { code?: string; message?: string; hint?: string } } | undefined)?.error;
      if (error) {
        reject(new EngineError(error.code ?? "internal", error.message ?? "the CLI failed", error.hint));
      } else if (code !== 0 || reply === undefined) {
        const detail = Buffer.concat(err).toString("utf8").trim() || text || `exit code ${code}`;
        reject(new EngineError("internal", `\`changewalk ${args[0]}\` failed: ${detail}`));
      } else {
        resolve(reply);
      }
    });
    child.stdin.end(input === undefined ? "" : JSON.stringify(input));
  });
}

// ---- The CLI's JSON, and how it reads into the shapes above -------------------

interface WireNote {
  id?: number;
  author: string;
  body: string;
  created_at?: string;
}

interface WireThread {
  id: string;
  path?: string;
  start_line?: number;
  line?: number;
  old_side: boolean;
  resolved: boolean;
  resolvable: boolean;
  created_at?: string;
  notes: WireNote[];
}

export function threadFrom(wire: WireThread): RemoteThread {
  return {
    id: wire.id,
    path: wire.path,
    startLine: wire.start_line,
    line: wire.line,
    oldSide: wire.old_side,
    resolved: wire.resolved,
    resolvable: wire.resolvable,
    createdAt: wire.created_at,
    notes: wire.notes.map((note) => ({ id: note.id, author: note.author, body: note.body, createdAt: note.created_at })),
  };
}

interface WireStanding {
  approved_by: string[];
  user_has_approved: boolean;
  reviewer_state: ReviewerState;
}

/** One review's calls to the CLI, bound to its hand-off file. */
export class Engine {
  /** Approvals and standing come from one call; both readers share it. */
  private standing: Promise<WireStanding> | undefined;

  constructor(
    private readonly cli: string | undefined,
    private readonly handoffFile: string,
    private readonly repo: string,
  ) {}

  private run(subcommand: string, flags: string[] = [], input?: unknown): Promise<unknown> {
    return runCli(this.cli, [subcommand, "--handoff", this.handoffFile, "--repo", this.repo, ...flags], input);
  }

  async threads(): Promise<{ onLines: RemoteThread[]; onChange: RemoteThread[] }> {
    const reply = (await this.run("threads")) as { on_lines: WireThread[]; on_change: WireThread[] };
    return { onLines: reply.on_lines.map(threadFrom), onChange: reply.on_change.map(threadFrom) };
  }

  /** Fresh on the first reader after a write; shared by the two readers of one reload. */
  private readStanding(): Promise<WireStanding> {
    if (!this.standing) {
      this.standing = this.run("standing") as Promise<WireStanding>;
      const forget = () => (this.standing = undefined);
      void this.standing.then(forget, forget);
    }
    return this.standing;
  }

  async approvals(): Promise<Approvals> {
    const standing = await this.readStanding();
    return { approvedBy: standing.approved_by, userHasApproved: standing.user_has_approved };
  }

  async reviewerState(): Promise<ReviewerState> {
    return (await this.readStanding()).reviewer_state;
  }

  async issues(): Promise<RelatedIssue[]> {
    return ((await this.run("issues")) as { issues: RelatedIssue[] }).issues;
  }

  async reply(thread: string, body: string): Promise<void> {
    await this.run("reply", ["--thread", thread], { body });
  }

  async resolve(thread: string, resolved: boolean): Promise<void> {
    await this.run("resolve", resolved ? ["--thread", thread] : ["--thread", thread, "--reopen"]);
  }

  async editNote(thread: string, note: number, body: string): Promise<void> {
    await this.run("edit-note", ["--thread", thread, "--note", String(note)], { body });
  }

  async startThread(body: string): Promise<void> {
    await this.run("start-thread", [], { body });
  }

  async comment(body: string): Promise<void> {
    await this.run("comment", [], { body });
  }

  async post(drafts: Draft[]): Promise<{ posted: string[]; failed: PostFailure[] }> {
    const wire = drafts.map((draft) => ({
      id: draft.id,
      path: draft.path,
      start_line: draft.startLine,
      line: draft.line,
      body: draft.body,
    }));
    // Each posted draft also names the thread it opened; the review reloads
    // its threads after posting, so the ids are all it needs here.
    const reply = (await this.run("post", [], { drafts: wire })) as {
      posted: { id: string; thread_id: string; note_id?: number }[];
      failed: PostFailure[];
    };
    return { posted: reply.posted.map((draft) => draft.id), failed: reply.failed };
  }

  async setApproval(approve: boolean): Promise<void> {
    await this.run("approve", approve ? [] : ["--withdraw"]);
  }

  async setChangesRequested(requested: boolean, body?: string): Promise<void> {
    await this.run("request-changes", requested ? [] : ["--withdraw"], body ? { body } : {});
  }

  async uploads(): Promise<Upload[]> {
    const reply = (await this.run("uploads")) as { uploads: { key: string; file_name: string; cache_name: string }[] };
    return reply.uploads.map((upload) => ({ key: upload.key, fileName: upload.file_name, cacheName: upload.cache_name }));
  }

  async download(upload: Upload, out: string): Promise<void> {
    await this.run("upload", ["--key", upload.key, "--out", out]);
  }
}

/** The upload key a description link points at: the part from `/uploads/`
 *  on, which is how `uploads` names it, whether the link is relative or
 *  carries the project's address. */
export function uploadKeyOf(link: string): string | undefined {
  const at = link.indexOf("/uploads/");
  return at < 0 ? undefined : link.slice(at);
}

export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
