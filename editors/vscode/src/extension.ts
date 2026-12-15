// changewalk for VS Code and Cursor.
//
// A review opens in one of two ways:
//
//   CLI     the CLI checks the change's branch out, writes it as JSON, and opens
//           vscode://changewalk.changewalk/review?repo=<dir>&base=<ref>&mr=<file>&ack=<file>
//           (Cursor uses the cursor:// scheme; the handler is the same)
//   editor  "changewalk: Review this branch" reviews the branch that is
//           checked out, with no CLI
//
// Either way the extension asks the model for the reading order and notes
// itself (guide.ts), opens an ordered multi-file diff, and opens the review
// session: threads, notes, drafts, verdicts, and the description panel.
//
// While the review is open, the working tree is watched. When its files
// have changed and then held still, the guide is made again:
//
//   file changes ─► quiet ─► guide again ─► reasons and notes redrawn
//                                        └► new order or files? offer to
//                                           open the diff again

import * as vscode from "vscode";
import { promises as fs } from "fs";
import * as path from "path";
import { Handoff, OrderedFile, changeNumber, localHandoff, readHandoff } from "./handoff";
import { GitApi, activateGitExtension } from "./git";
import { EngineError, errorText } from "./engine";
import { GuideRequest, makeGuide, refreshTimes } from "./guide";
import {
  FileChange,
  Refresher,
  ReviewLaunch,
  ackFileIsSafe,
  changedFiles,
  currentBranch,
  defaultBase,
  fallbackBase,
  order,
  parseReviewUri,
  resolveBase,
} from "./review";
import { ReviewSession } from "./session";

/** A URI scheme whose content is always empty, for the base side of an
 *  added file's diff. Works the same in VS Code and Cursor. */
const EMPTY_SCHEME = "changewalk-empty";

/** The review open now. One at a time: opening another replaces it. */
let active: ReviewSession | undefined;
/** The guide of the review open now, while the model still writes it. */
let activeGuide: GuideRun | undefined;
/** What makes the guide again when the diff of the review open now changes. */
let activeWatch: vscode.Disposable | undefined;
let extensionContext: vscode.ExtensionContext | undefined;

/** What the extension tells of the review open now. The tests that run in
 *  the editor read it; nothing else does. */
export interface ChangewalkApi {
  /** The files in reading order, with the notes written so far; nothing
   *  when the model gave no order. */
  reading(): OrderedFile[] | undefined;
  /** How many of the model's notes are drawn on the diff. */
  notesShown(): number;
}

export function activate(context: vscode.ExtensionContext): ChangewalkApi {
  extensionContext = context;
  const run = (fn: (session: ReviewSession) => Promise<void>) => async (): Promise<void> => {
    if (!active) {
      throw new Error("no review is open; open one from the CLI, or run “changewalk: Review this branch”");
    }
    await fn(active);
  };
  context.subscriptions.push(
    vscode.workspace.registerTextDocumentContentProvider(EMPTY_SCHEME, {
      provideTextDocumentContent: () => "",
    }),
    vscode.window.registerUriHandler({
      handleUri: (uri) => {
        void handleUri(uri).catch(reportError);
      },
    }),
    vscode.commands.registerCommand("changewalk.reviewBranch", () => reviewBranch().catch(reportError)),
    vscode.commands.registerCommand("changewalk.openReviewFromFile", async (fileArg?: unknown) => {
      // A string argument lets the CLI, a test, or a keybinding open a
      // review straight away; without one we ask.
      const file =
        typeof fileArg === "string"
          ? fileArg
          : await vscode.window.showInputBox({
              prompt: "Path to the changewalk hand-off JSON",
              ignoreFocusOut: true,
            });
      if (file) {
        await openReview({ mr: file }).catch(reportError);
      }
    }),
    vscode.commands.registerCommand("changewalk.postReview", () => run((s) => s.postReview())().catch(reportError)),
    vscode.commands.registerCommand("changewalk.approve", () => run((s) => s.verdict("approve"))().catch(reportError)),
    vscode.commands.registerCommand("changewalk.requestChanges", () =>
      run((s) => s.verdict("requestChanges"))().catch(reportError),
    ),
    vscode.commands.registerCommand("changewalk.markReviewed", () => run((s) => s.markReviewed())().catch(reportError)),
    vscode.commands.registerCommand("changewalk.replyToThread", (reply: vscode.CommentReply) =>
      run((s) => s.reply(reply))().catch(reportError),
    ),
    vscode.commands.registerCommand("changewalk.toggleResolved", (thread: vscode.CommentThread) =>
      run((s) => s.toggleResolved(thread))().catch(reportError),
    ),
    vscode.commands.registerCommand("changewalk.editComment", (comment: vscode.Comment) =>
      run((s) => s.editComment(comment))().catch(reportError),
    ),
    vscode.commands.registerCommand("changewalk.discardDraft", (thread: vscode.CommentThread) =>
      run(async (s) => s.discardDraft(thread))().catch(reportError),
    ),
    { dispose: closeReview },
  );
  return {
    reading: () => activeGuide?.reading,
    notesShown: () => active?.notesShown ?? 0,
  };
}

export function deactivate(): void {
  closeReview();
}

function closeReview(): void {
  activeWatch?.dispose();
  activeWatch = undefined;
  activeGuide?.stop();
  activeGuide = undefined;
  active?.dispose();
  active = undefined;
}

async function handleUri(uri: vscode.Uri): Promise<void> {
  const launch = parseReviewUri(uri.path, uri.query);
  // Told first: the CLI only needs to know the launch arrived, and any
  // failure past here is reported in the editor.
  if (launch.ack && ackFileIsSafe(launch.ack)) {
    await fs.writeFile(launch.ack, "", { flag: "wx" }).catch(() => undefined);
  }
  await openReview(launch);
}

/** Opens the review the CLI handed over. */
async function openReview(launch: ReviewLaunch): Promise<void> {
  const handoff = await readHandoff(launch.mr);
  const repo = launch.repo ?? handoff.repo ?? firstWorkspaceFolder();
  if (launch.repo && handoff.repo && (await fs.realpath(launch.repo)) !== (await fs.realpath(handoff.repo))) {
    throw new Error("the review URL and hand-off name different worktrees");
  }
  if (!repo) {
    throw new Error("no repository for the review; open the clone, or launch from the CLI");
  }
  const baseRef = launch.base ?? fallbackBase(handoff.target_branch);
  const baseSha = handoff.review_base_sha ?? (await resolveBase(repo, baseRef));
  await showReview(handoff, launch.mr, repo, baseSha, {
    title: handoff.title,
    description: handoff.description ?? "",
  });
}

/** Reviews the branch checked out in the workspace, with no CLI: its diff
 *  against the default branch, uncommitted work and all. */
async function reviewBranch(): Promise<void> {
  const repo = firstWorkspaceFolder();
  if (!repo) {
    throw new Error("no folder is open; open the clone of the branch to review");
  }
  const base = await defaultBase(repo);
  const baseSha = await resolveBase(repo, base);
  const handoff = localHandoff(repo, await currentBranch(repo), base.replace(/^origin\//, ""));
  // No hand-off file: a local branch asks the host nothing, so none is read.
  await showReview(handoff, "", repo, baseSha, {});
}

/** Opens the diff of `repo` against `baseSha` in reading order, then the
 *  review session. `change` is what the model is told of the change. */
async function showReview(
  handoff: Handoff,
  handoffFile: string,
  repo: string,
  baseSha: string,
  change: { title?: string; description?: string },
): Promise<void> {
  const git = await activateGitExtension();
  if (!git) {
    throw new SetupError("the Git extension is not available, so the diff cannot be shown; enable the built-in Git extension");
  }
  let entries = await changedFiles(repo, baseSha, !!handoff.local);
  if (entries.size === 0) {
    void vscode.window.showInformationMessage(`${changeNumber(handoff)} has no changed files to review.`);
    return;
  }

  closeReview();
  const request: GuideRequest = { repo, base: baseSha, untracked: !!handoff.local, ...change };
  const guide = startGuide(request);
  activeGuide = guide;
  // The diff opens once the files have an order. The notes come after.
  await vscode.window.withProgress(
    { location: vscode.ProgressLocation.Notification, title: "changewalk: making the reading order", cancellable: true },
    (_, skip) => Promise.race([guide.ordered, new Promise<void>((resolve) => skip.onCancellationRequested(() => resolve()))]),
  );
  if (activeGuide !== guide) {
    // Another review was opened while this one waited for its order.
    return;
  }
  const files = order([...entries.keys()], guide.reading);
  await openDiff(handoff, repo, git, baseSha, files, entries);

  void vscode.commands.executeCommand("setContext", "changewalk.reviewing", true);
  const session = new ReviewSession({
    context: requireContext(),
    handoff,
    handoffFile,
    repo,
    reading: readingOrder(guide.reading, files),
    files,
    leftUri: (file) => (entries.get(file) === "A" ? undefined : git.toGitUri(vscode.Uri.file(path.join(repo, file)), baseSha)),
    openChangesSinceReview: (sha) => openDiffAgainst(handoff, repo, git, sha),
  });
  active = session;
  guide.onChange = () => session.setReading(readingOrder(guide.reading, files));
  await session.start();

  // ---- The diff changes under the open review ----
  /** The guide on screen, and the files the diff tab shows, in its order. */
  let shown = guide;
  let inTab = files;
  /** The file list last offered for the tab, so one list is offered once. */
  let offered = "";
  let refreshing: GuideRun | undefined;
  const listed = (list: string[]) => list.join("\0");
  // Reasons and notes are redrawn in place. A tab cannot take a new file
  // list, and to open it again would lose a comment being typed, so that
  // is offered and the reviewer picks the moment.
  const draw = (reading: OrderedFile[] | undefined) => {
    const now = order([...entries.keys()], reading);
    session.setReading(readingOrder(reading, now), now);
    if (listed(now) === listed(inTab) || listed(now) === offered) {
      return;
    }
    offered = listed(now);
    const open = "Open in the new order";
    void vscode.window.showInformationMessage("changewalk: the diff changed, and its files have a new reading order.", open).then(async (choice) => {
      if (choice !== open || active !== session) {
        return;
      }
      inTab = order([...entries.keys()], shown.reading);
      await reopenDiff(handoff, repo, git, baseSha, inTab, entries).catch(reportError);
    });
  };
  const refresh = async (): Promise<void> => {
    // With no guide on screen there is none to keep right.
    if (active !== session || !shown.reading) {
      return;
    }
    // The guide on screen is made first: it is the one the next keeps from.
    await shown.finished;
    entries = await changedFiles(repo, baseSha, !!handoff.local);
    const next = startGuide({ ...request, shown: shown.diff }, true);
    refreshing = next;
    next.onChange = () => {
      if (active === session) {
        shown = next;
        activeGuide = next;
        draw(next.reading);
      }
    };
    await next.finished;
    refreshing = undefined;
  };
  const watch = watchWorkingTree(repo, refresh);
  activeWatch = {
    dispose: () => {
      watch.dispose();
      refreshing?.stop();
    },
  };
}

/** Calls `refresh` when files of the clone have changed and then held
 *  still. Git's own files are left out: the diff is against a commit, so
 *  only the working tree changes it. */
function watchWorkingTree(repo: string, refresh: () => Promise<void>): vscode.Disposable {
  const { quietMs, latestMs } = refreshTimes();
  const refresher = new Refresher(quietMs, latestMs, refresh);
  const watcher = vscode.workspace.createFileSystemWatcher(new vscode.RelativePattern(vscode.Uri.file(repo), "**"));
  const changed = (uri: vscode.Uri) => {
    if (path.relative(repo, uri.fsPath).split(path.sep)[0] !== ".git") {
      refresher.changed();
    }
  };
  watcher.onDidChange(changed);
  watcher.onDidCreate(changed);
  watcher.onDidDelete(changed);
  return {
    dispose: () => {
      watcher.dispose();
      refresher.dispose();
    },
  };
}

/** A guide being made: the reading order as it is so far. */
interface GuideRun {
  /** The files in reading order, with the notes written so far. Undefined
   *  until the model has ordered them, and for good when it could not, or
   *  when the guide on screen still holds. */
  reading: OrderedFile[] | undefined;
  /** The name of the diff the guide is of; empty until the guide is made. */
  diff: string;
  /** Settles when the order is known, or is known not to come. */
  ordered: Promise<void>;
  /** Settles when the guide is made, or is known not to come. */
  finished: Promise<void>;
  /** Called when `reading` changes after `ordered` has settled. */
  onChange?: () => void;
  stop(): void;
}

/** Asks for the guide of a diff. It never throws: with no order the review
 *  opens in git's order, and a warning says why. A `refresh` is a guide of
 *  a diff that changed under the review: it works unseen, and what goes
 *  wrong is logged, since the guide on screen stays. */
function startGuide(request: GuideRequest, refresh = false): GuideRun {
  const abort = new AbortController();
  let settle = (): void => undefined;
  let finish = (): void => undefined;
  const run: GuideRun = {
    reading: undefined,
    diff: "",
    ordered: new Promise<void>((resolve) => (settle = resolve)),
    finished: new Promise<void>((resolve) => (finish = resolve)),
    stop: () => abort.abort(),
  };
  if (!vscode.workspace.getConfiguration("changewalk").get<boolean>("readingOrder", true)) {
    settle();
    finish();
    return run;
  }
  const changed = (reading: OrderedFile[]) => {
    run.reading = reading;
    settle();
    run.onChange?.();
  };
  const warn = (message: string) => {
    if (refresh) {
      console.warn(`changewalk: ${message}`);
    } else {
      void vscode.window.showWarningMessage(`changewalk: ${message}`);
    }
  };
  const made = makeGuide(
    request,
    (shown) => {
      if ("order" in shown) {
        changed(shown.order);
      } else if (run.reading) {
        const { path: file, notes } = shown.notes;
        changed(run.reading.map((entry) => (entry.path === file ? { ...entry, notes } : entry)));
      }
    },
    abort.signal,
  );
  if (!refresh) {
    void vscode.window.setStatusBarMessage("$(sync~spin) changewalk: writing the reading order and notes", made.catch(() => undefined));
  }
  made
    .then(({ guide, warning, diff }) => {
      run.diff = diff;
      if (guide) {
        changed(guide.order);
      }
      if (warning) {
        warn(warning);
      }
    })
    .catch((error) => {
      if (!abort.signal.aborted) {
        warn(`no reading order: ${errorText(error)}`);
      }
    })
    .finally(() => {
      settle();
      finish();
    });
  return run;
}

/** Opens the changed files as one multi-file diff against `baseSha`. */
async function openDiff(
  handoff: Handoff,
  repo: string,
  git: GitApi,
  baseSha: string,
  files: string[],
  entries: Map<string, FileChange>,
): Promise<void> {
  const resources = files.map((file) => {
    const fileUri = vscode.Uri.file(path.join(repo, file));
    const empty = vscode.Uri.from({ scheme: EMPTY_SCHEME, path: file });
    const status = entries.get(file);
    const original = status === "A" ? empty : git.toGitUri(fileUri, baseSha);
    return [fileUri, original, status === "D" ? empty : fileUri];
  });
  await vscode.commands.executeCommand("vscode.changes", diffTitle(handoff), resources);
}

function diffTitle(handoff: Handoff): string {
  return `Review ${changeNumber(handoff)} · ${handoff.title}`;
}

/** Opens the diff again with `files`, in place of the tabs that show it
 *  now. A tab with unsaved work stays open. */
async function reopenDiff(
  handoff: Handoff,
  repo: string,
  git: GitApi,
  baseSha: string,
  files: string[],
  entries: Map<string, FileChange>,
): Promise<void> {
  const title = diffTitle(handoff);
  const old = vscode.window.tabGroups.all.flatMap((group) => group.tabs).filter((tab) => tab.label === title && !tab.isDirty);
  await openDiff(handoff, repo, git, baseSha, files, entries);
  await Promise.resolve(vscode.window.tabGroups.close(old, true)).catch(() => undefined);
}

/** Opens the diff against a commit, with the same files in the same order. */
async function openDiffAgainst(handoff: Handoff, repo: string, git: GitApi, sha: string): Promise<void> {
  const entries = await changedFiles(repo, sha, !!handoff.local);
  if (entries.size === 0) {
    void vscode.window.showInformationMessage("Nothing has changed since your review.");
    return;
  }
  await openDiff(handoff, repo, git, sha, [...entries.keys()], entries);
}

/** The files in the order shown, each with its reason and notes where the guide has them. */
function readingOrder(reading: OrderedFile[] | undefined, files: string[]): OrderedFile[] {
  const byPath = new Map((reading ?? []).map((entry) => [entry.path, entry]));
  return files.map((file) => byPath.get(file) ?? { path: file });
}

function requireContext(): vscode.ExtensionContext {
  if (!extensionContext) {
    throw new Error("changewalk is not activated");
  }
  return extensionContext;
}

function firstWorkspaceFolder(): string | undefined {
  return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
}

/** A failure the editor's setup causes, not the change. */
class SetupError extends Error {}

const RUN_DOCTOR = "Run changewalk doctor";

/** Engine error codes whose cause is the editor's setup, not the change:
 *  a login to renew, a missing or unrunnable CLI, a schema mismatch. These
 *  offer the doctor button; a host or network error does not. */
const SETUP_CODES = new Set(["auth", "schema", "cli_missing", "handoff"]);

/** Shows an error. One the setup causes offers to run `changewalk doctor`,
 *  which checks the tools and logins the review needs. */
function reportError(error: unknown): void {
  const message = `changewalk: ${error instanceof Error ? error.message : String(error)}`;
  const fromSetup =
    error instanceof SetupError ||
    (error instanceof EngineError && SETUP_CODES.has(error.code));
  if (!fromSetup) {
    void vscode.window.showErrorMessage(message);
    return;
  }
  void vscode.window.showErrorMessage(message, RUN_DOCTOR).then((choice) => {
    if (choice === RUN_DOCTOR) {
      const terminal = vscode.window.createTerminal("changewalk doctor");
      terminal.show();
      terminal.sendText("changewalk doctor");
    }
  });
}
