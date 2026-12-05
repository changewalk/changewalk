// The review backend seam. One open review talks to its host through this
// interface; the session does not know the host. Every backend that has a
// host goes through the changewalk CLI (engine.ts), which holds the login,
// the GitLab and GitHub clients, and comment placement.

import { Approvals, Draft, Engine, PostFailure, RelatedIssue, RemoteThread, ReviewerState, Upload } from "./engine";
import { constants, accessSync } from "fs";
import { homedir } from "os";
import * as path from "path";
import { Handoff } from "./handoff";

export interface ReviewBackend {
  /** Threads on lines, and threads on the change itself. */
  fetchThreads(): Promise<{ onLines: RemoteThread[]; onChange: RemoteThread[] }>;
  fetchApprovals(): Promise<Approvals>;
  fetchReviewerState(): Promise<ReviewerState>;
  fetchRelatedIssues(): Promise<RelatedIssue[]>;
  replyToThread(discussionId: string, body: string): Promise<void>;
  setThreadResolved(discussionId: string, resolved: boolean): Promise<void>;
  updateNote(discussionId: string, noteId: number, body: string): Promise<void>;
  startThread(body: string): Promise<void>;
  /** A plain comment on the change, how the review's summary is posted. */
  postNote(body: string): Promise<void>;
  /** Places each draft on the change's diff and posts it; one that cannot
   *  be placed or is refused is reported, and the rest still post. */
  postDrafts(drafts: Draft[]): Promise<{ posted: string[]; failed: PostFailure[] }>;
  setApproval(approve: boolean): Promise<void>;
  setChangesRequested(requested: boolean, body?: string): Promise<void>;
  /** Pictures in the description to prefetch; empty when they are plain links. */
  imageUploads(): Promise<Upload[]>;
  /** Downloads an upload to `file`. */
  fetchUpload(upload: Upload, file: string): Promise<void>;
}

function installedCli(): string | undefined {
  const dirs = [
    ...(process.env.PATH ?? "").split(path.delimiter),
    path.join(homedir(), ".local/bin"), path.join(homedir(), ".cargo/bin"),
    "/opt/homebrew/bin", "/usr/local/bin",
  ];
  for (const dir of dirs.filter(path.isAbsolute)) {
    const cli = path.join(dir, "changewalk");
    try {
      accessSync(cli, constants.X_OK);
      return cli;
    } catch {
      continue;
    }
  }
  return undefined;
}

/** A change on GitLab or GitHub, through the CLI. */
class CliBackend implements ReviewBackend {
  private readonly engine: Engine;

  constructor(repo: string, handoffFile: string) {
    this.engine = new Engine(installedCli(), handoffFile, repo);
  }

  fetchThreads(): Promise<{ onLines: RemoteThread[]; onChange: RemoteThread[] }> {
    return this.engine.threads();
  }

  fetchApprovals(): Promise<Approvals> {
    return this.engine.approvals();
  }

  fetchReviewerState(): Promise<ReviewerState> {
    return this.engine.reviewerState();
  }

  fetchRelatedIssues(): Promise<RelatedIssue[]> {
    return this.engine.issues();
  }

  replyToThread(discussionId: string, body: string): Promise<void> {
    return this.engine.reply(discussionId, body);
  }

  setThreadResolved(discussionId: string, resolved: boolean): Promise<void> {
    return this.engine.resolve(discussionId, resolved);
  }

  updateNote(discussionId: string, noteId: number, body: string): Promise<void> {
    return this.engine.editNote(discussionId, noteId, body);
  }

  startThread(body: string): Promise<void> {
    return this.engine.startThread(body);
  }

  postNote(body: string): Promise<void> {
    return this.engine.comment(body);
  }

  postDrafts(drafts: Draft[]): Promise<{ posted: string[]; failed: PostFailure[] }> {
    return this.engine.post(drafts);
  }

  setApproval(approve: boolean): Promise<void> {
    return this.engine.setApproval(approve);
  }

  setChangesRequested(requested: boolean, body?: string): Promise<void> {
    return this.engine.setChangesRequested(requested, body);
  }

  imageUploads(): Promise<Upload[]> {
    return this.engine.uploads();
  }

  fetchUpload(upload: Upload, file: string): Promise<void> {
    return this.engine.download(upload, file);
  }
}

/** A local branch, which has no change on the host yet: there is nothing
 *  there to read, and nowhere to write a comment or a verdict. */
class LocalBackend implements ReviewBackend {
  private refuse(): never {
    throw new Error("this is a local branch, with no change on the host yet");
  }

  async fetchThreads(): Promise<{ onLines: RemoteThread[]; onChange: RemoteThread[] }> {
    return { onLines: [], onChange: [] };
  }

  async fetchApprovals(): Promise<Approvals> {
    return { approvedBy: [], userHasApproved: false };
  }

  async fetchReviewerState(): Promise<ReviewerState> {
    return "unreviewed";
  }

  async fetchRelatedIssues(): Promise<RelatedIssue[]> {
    return [];
  }

  async replyToThread(): Promise<void> {
    this.refuse();
  }

  async setThreadResolved(): Promise<void> {
    this.refuse();
  }

  async updateNote(): Promise<void> {
    this.refuse();
  }

  async startThread(): Promise<void> {
    this.refuse();
  }

  async postNote(): Promise<void> {
    this.refuse();
  }

  async postDrafts(): Promise<{ posted: string[]; failed: PostFailure[] }> {
    this.refuse();
  }

  async setApproval(): Promise<void> {
    this.refuse();
  }

  async setChangesRequested(): Promise<void> {
    this.refuse();
  }

  async imageUploads(): Promise<Upload[]> {
    return [];
  }

  async fetchUpload(): Promise<void> {
    this.refuse();
  }
}

/** The backend for the change. A local branch is on no host, whichever
 *  forge its clone points at, so it asks nothing. */
export function makeBackend(repo: string, handoff: Handoff, handoffFile: string): ReviewBackend {
  return handoff.local ? new LocalBackend() : new CliBackend(repo, handoffFile);
}
