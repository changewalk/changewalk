// The reading order and notes of a diff, made in the editor.
//
// The logic is the guide crate (../../../guide), built to WebAssembly: the
// same code Zed compiles in. It decides every step and does no input or
// output; this file is the hands. It runs the programs, posts the requests
// and reads the files the crate asks for, and reports back:
//
//   step(start) ─► run git … ─► step(ran) ─► … ─► ask the model ─► done
//
// See `Next` and `Event` in guide/src/job.rs for the whole exchange.
//
// When the diff changes under an open review, the editor makes the guide
// again and says which diff it shows a guide of. The crate then keeps what
// still holds of the last guide, and asks the model for the rest.

import { spawn } from "child_process";
import { constants, promises as fs, readFileSync } from "fs";
import { tmpdir } from "os";
import * as path from "path";
import { OrderedFile, ReviewNote } from "./handoff";

/** What the editor knows of the diff on screen. */
export interface GuideRequest {
  /** The clone the diff is in. */
  repo: string;
  /** What the diff is against: a branch or a commit. */
  base: string;
  /** Whether the diff shows files git does not track yet. */
  untracked: boolean;
  /** The change's title and description, when there is a change. */
  title?: string;
  description?: string;
  /** The `diff` of the guide on screen, when the diff may have changed
   *  under it. No guide comes back when that guide still holds. */
  shown?: string;
}

/** A whole guide: the files in reading order, each with its reason and notes. */
export interface Guide {
  guide_version: number;
  order: OrderedFile[];
}

/** One file's notes, as soon as the model has written them. */
export interface FileNotes {
  notes: { path: string; notes: ReviewNote[] };
}

/** What the crate hands over to draw while the guide is made: the order
 *  first, then each file's notes. */
export type Shown = Guide | FileNotes;

// ---- The crate's side of the exchange, as its JSON ----------------------------

type Next =
  | { do: "run"; program: string; args: string[]; env: [string, string][]; stdin: string; in_repo: boolean; lines: boolean; idle_secs: number }
  | { do: "find"; name: string; dirs: string[] }
  | { do: "post"; url: string; headers: [string, string][]; body: string; idle_secs: number }
  | { do: "read"; file: string }
  | { do: "write"; file: string; text: string }
  | { do: "more" }
  | { do: "done"; review: Guide | null; warning: string | null; diff: string }
  | { do: "fail"; message: string };

interface Step {
  show: Shown[];
  next: Next;
}

type Event =
  | { event: "start" }
  | { event: "ran"; code: number; stdout: string; stderr: string }
  | { event: "line"; text: string }
  | { event: "found"; path: string | null }
  | { event: "posted"; status: number; body: string }
  | { event: "text"; text: string | null }
  | { event: "wrote" }
  | { event: "failed"; message: string };

// ---- The WebAssembly module ----------------------------------------------------

interface Exports {
  memory: { buffer: ArrayBuffer };
  guide_alloc(len: number): number;
  guide_free(ptr: number, len: number): void;
  guide_new(ptr: number, len: number): number;
  guide_step(job: number, ptr: number, len: number): bigint;
  guide_drop(job: number): void;
  guide_refresh_quiet_secs(): number;
  guide_refresh_latest_secs(): number;
}

/** `WebAssembly`, which Node provides and the Node type definitions leave out. */
declare const WebAssembly: {
  Module: new (bytes: Uint8Array) => object;
  Instance: new (module: object, imports: object) => { exports: unknown };
};

let loaded: Exports | undefined;

/** The crate, loaded once from `guide.wasm` beside this file's compiled form. */
function crate(): Exports {
  if (!loaded) {
    const bytes = readFileSync(path.join(__dirname, "guide.wasm"));
    loaded = new WebAssembly.Instance(new WebAssembly.Module(bytes), {}).exports as Exports;
  }
  return loaded;
}

/** Copies `text` into the crate's memory. The caller frees it. */
function give(text: string): [number, number] {
  const bytes = Buffer.from(text, "utf8");
  const ptr = crate().guide_alloc(bytes.length);
  // The memory may have moved when it grew, so the view is made after.
  new Uint8Array(crate().memory.buffer, ptr, bytes.length).set(bytes);
  return [ptr, bytes.length];
}

function start(request: object): number {
  const [ptr, len] = give(JSON.stringify(request));
  const job = crate().guide_new(ptr, len);
  crate().guide_free(ptr, len);
  if (job === 0) {
    throw new Error("the guide did not take the request");
  }
  return job;
}

function step(job: number, event: Event): Step {
  const [ptr, len] = give(JSON.stringify(event));
  const packed = crate().guide_step(job, ptr, len);
  crate().guide_free(ptr, len);
  const out = Number(packed >> 32n);
  const outLen = Number(packed & 0xffffffffn);
  const text = Buffer.from(new Uint8Array(crate().memory.buffer, out, outLen)).toString("utf8");
  crate().guide_free(out, outLen);
  return JSON.parse(text) as Step;
}

/** How long a changed diff must hold still before its guide is made again,
 *  and how long after a change it is made at the latest. The crate decides
 *  both, so every editor waits the same. */
export function refreshTimes(): { quietMs: number; latestMs: number } {
  return {
    quietMs: crate().guide_refresh_quiet_secs() * 1000,
    latestMs: crate().guide_refresh_latest_secs() * 1000,
  };
}

// ---- Making a guide ------------------------------------------------------------

/** Makes the guide of the diff of `request.base` against the working tree.
 *  `show` is called with the order as soon as the model gives it, then with
 *  each file's notes; a cached guide shows nothing and is returned whole.
 *  No guide comes back when the diff has no files, or is the one
 *  `request.shown` names. `diff` names the diff, for the `shown` of a later
 *  request. Throws when no order could be made; a guide that only lacks
 *  its notes has a `warning`. */
export async function makeGuide(
  request: GuideRequest,
  show: (shown: Shown) => void,
  signal?: AbortSignal,
): Promise<{ guide?: Guide; warning?: string; diff: string }> {
  const job = start({
    base: request.base,
    untracked: request.untracked,
    title: request.title ?? "",
    description: request.description ?? "",
    repo: request.repo,
    shown: request.shown ?? "",
    os: process.platform === "darwin" ? "macos" : process.platform === "win32" ? "windows" : "linux",
    env: process.env,
  });
  try {
    const onLine = (text: string) => step(job, { event: "line", text }).show.forEach(show);
    let { show: shown, next } = step(job, { event: "start" });
    for (;;) {
      shown.forEach(show);
      if (signal?.aborted) {
        throw new Error("the review was closed");
      }
      let event: Event;
      switch (next.do) {
        case "run":
          event = await run(next, request.repo, onLine, signal);
          break;
        case "post":
          event = await post(next, onLine, signal);
          break;
        case "find":
          event = { event: "found", path: await find(next.name, next.dirs) };
          break;
        case "read":
          event = { event: "text", text: await fs.readFile(next.file, "utf8").catch(() => null) };
          break;
        case "write": {
          // The cache is a nicety: a guide that cannot be kept is still shown.
          const { file, text } = next;
          await fs
            .mkdir(path.dirname(file), { recursive: true })
            .then(() => fs.writeFile(file, text))
            .catch(() => undefined);
          event = { event: "wrote" };
          break;
        }
        case "done":
          return { guide: next.review ?? undefined, warning: next.warning ?? undefined, diff: next.diff };
        case "fail":
          throw new Error(next.message);
        case "more":
          throw new Error("the guide asked for more lines with nothing running");
      }
      ({ show: shown, next } = step(job, event));
    }
  } finally {
    crate().guide_drop(job);
  }
}

/** Runs a program to its end. With `lines`, each line of its output goes to
 *  `onLine` as it comes, and a program that writes nothing for too long is
 *  stopped. */
function run(
  next: Extract<Next, { do: "run" }>,
  repo: string,
  onLine: (line: string) => void,
  signal?: AbortSignal,
): Promise<Event> {
  return new Promise((resolve) => {
    const child = spawn(next.program, next.args, {
      cwd: next.in_repo ? repo : tmpdir(),
      env: { ...process.env, ...Object.fromEntries(next.env) },
      stdio: ["pipe", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    let rest = "";
    let failure: string | undefined;
    const stop = (why: string) => {
      failure = why;
      child.kill();
    };
    const idle = new IdleTimer(next.lines ? next.idle_secs : 0, () => stop("no reply in time"));
    const onAbort = () => stop("the review was closed");
    signal?.addEventListener("abort", onAbort);

    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk: string) => {
      if (!next.lines) {
        stdout += chunk;
        return;
      }
      idle.reset();
      const lines = (rest + chunk).split("\n");
      rest = lines.pop() ?? "";
      lines.forEach(onLine);
    });
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk: string) => (stderr += chunk));
    // A program that ends without reading its input must not stop the editor.
    child.stdin.on("error", () => undefined);
    child.stdin.end(next.stdin);

    const finish = (event: Event) => {
      idle.stop();
      signal?.removeEventListener("abort", onAbort);
      resolve(event);
    };
    child.on("error", (error) => finish({ event: "failed", message: `could not run ${next.program}: ${error.message}` }));
    child.on("close", (code) => {
      if (failure) {
        finish({ event: "failed", message: failure });
        return;
      }
      if (rest) {
        onLine(rest);
      }
      finish({ event: "ran", code: code ?? -1, stdout, stderr });
    });
  });
}

/** Posts a request. A reply of status 200 goes to `onLine` a line at a time;
 *  any other comes back whole. */
async function post(
  next: Extract<Next, { do: "post" }>,
  onLine: (line: string) => void,
  signal?: AbortSignal,
): Promise<Event> {
  const abort = new AbortController();
  let failure: string | undefined;
  const stop = (why: string) => {
    failure = why;
    abort.abort();
  };
  const idle = new IdleTimer(next.idle_secs, () => stop("no reply in time"));
  const onAbort = () => stop("the review was closed");
  signal?.addEventListener("abort", onAbort);
  try {
    const response = await fetch(next.url, {
      method: "POST",
      headers: Object.fromEntries(next.headers),
      body: next.body,
      signal: abort.signal,
    });
    if (response.status !== 200 || !response.body) {
      return { event: "posted", status: response.status, body: await response.text() };
    }
    const decoder = new TextDecoder();
    const reader = response.body.getReader();
    let rest = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      idle.reset();
      const lines = (rest + decoder.decode(value, { stream: true })).split("\n");
      rest = lines.pop() ?? "";
      lines.forEach((line) => onLine(line.replace(/\r$/, "")));
    }
    if (rest) {
      onLine(rest);
    }
    return { event: "posted", status: 200, body: "" };
  } catch (error) {
    return { event: "failed", message: failure ?? (error instanceof Error ? error.message : String(error)) };
  } finally {
    idle.stop();
    signal?.removeEventListener("abort", onAbort);
  }
}

/** The first of `dirs` that holds a program called `name`. */
async function find(name: string, dirs: string[]): Promise<string | null> {
  for (const dir of dirs.filter((dir) => path.isAbsolute(dir))) {
    const file = path.join(dir, name);
    const runnable = await fs.access(file, constants.X_OK).then(
      () => true,
      () => false,
    );
    if (runnable) {
      return file;
    }
  }
  return null;
}

/** Calls `onIdle` when `reset` has not been called for `seconds`. Zero
 *  seconds never does. */
class IdleTimer {
  private timer: NodeJS.Timeout | undefined;

  constructor(
    private readonly seconds: number,
    private readonly onIdle: () => void,
  ) {
    this.reset();
  }

  reset(): void {
    this.stop();
    if (this.seconds > 0) {
      this.timer = setTimeout(this.onIdle, this.seconds * 1000);
    }
  }

  stop(): void {
    clearTimeout(this.timer);
  }
}
