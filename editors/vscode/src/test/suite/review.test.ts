// Runs inside a real VS Code. Opens a review from the hand-off the CLI wrote
// (synthetic fixture, or a live PR via CW_E2E_*) and asserts the diff and the
// description both opened, with tabs that match the change the hand-off names.

import * as assert from "assert";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";

describe("changewalk review in the editor", () => {
  it("opens the description and the diff for a hand-off", async () => {
    const extension = vscode.extensions.getExtension("changewalk.changewalk");
    assert.ok(extension, "the changewalk extension is not present");
    await extension.activate();

    const handoffPath = process.env.CW_TEST_HANDOFF;
    assert.ok(handoffPath, "CW_TEST_HANDOFF is not set");
    const handoff = JSON.parse(fs.readFileSync(handoffPath, "utf8")) as { iid: number; forge: string };
    const number = `${handoff.forge === "github" ? "#" : "!"}${handoff.iid}`;

    // The test checks what opens, not what a model says of it.
    await vscode.workspace.getConfiguration("changewalk").update("readingOrder", false, vscode.ConfigurationTarget.Global);
    await vscode.commands.executeCommand("changewalk.openReviewFromFile", handoffPath);
    // The command awaits the open, but the editor registers tabs on the next
    // tick; give it a moment before reading them.
    await new Promise((resolve) => setTimeout(resolve, 1500));

    const labels = vscode.window.tabGroups.all.flatMap((group) => group.tabs).map((tab) => tab.label);
    assert.ok(
      labels.some((label) => label.startsWith(number)),
      `no description tab for ${number}; open tabs: ${labels.join(" | ")}`,
    );
    assert.ok(
      labels.some((label) => label.startsWith(`Review ${number}`)),
      `no diff tab for ${number}; open tabs: ${labels.join(" | ")}`,
    );
  });

  it("reviews the checked-out branch with no hand-off", async () => {
    await vscode.workspace.getConfiguration("changewalk").update("readingOrder", false, vscode.ConfigurationTarget.Global);
    await vscode.commands.executeCommand("changewalk.reviewBranch");
    await new Promise((resolve) => setTimeout(resolve, 1500));

    const labels = vscode.window.tabGroups.all.flatMap((group) => group.tabs).map((tab) => tab.label);
    assert.ok(
      labels.some((label) => label.startsWith("Review local")),
      `no diff tab for the branch; open tabs: ${labels.join(" | ")}`,
    );
  });

  it("makes the reading order and notes in the editor, with no CLI", async function () {
    if (!process.env.CW_TEST_FAKE_CLAUDE) {
      // A live run would ask a real model.
      this.skip();
    }
    const extension = vscode.extensions.getExtension("changewalk.changewalk");
    assert.ok(extension, "the changewalk extension is not present");
    const api = (await extension.activate()) as {
      reading(): { path: string; reason?: string; notes?: { line: number; text: string }[] }[] | undefined;
      notesShown(): number;
    };
    await vscode.workspace.getConfiguration("changewalk").update("readingOrder", true, vscode.ConfigurationTarget.Global);
    // The command returns once the files have an order and the diff is open.
    await vscode.commands.executeCommand("changewalk.reviewBranch");
    assert.deepEqual(
      api.reading()?.map((entry) => entry.path),
      ["base.txt", "added.txt"],
      "the files are not in the model's order",
    );
    assert.equal(api.reading()?.[0].reason, "Changes the base line.");

    // The notes come after, a file at a time.
    for (let waited = 0; waited < 20000 && api.notesShown() === 0; waited += 250) {
      await new Promise((resolve) => setTimeout(resolve, 250));
    }
    assert.deepEqual(api.reading()?.[0].notes, [{ line: 1, text: "The base line changes here." }]);
    assert.equal(api.notesShown(), 1, "the note is not drawn on the diff");
    const labels = vscode.window.tabGroups.all.flatMap((group) => group.tabs).map((tab) => tab.label);
    assert.ok(labels.some((label) => label.startsWith("Review local")), `no diff tab; open tabs: ${labels.join(" | ")}`);
  });

  it("makes the guide again when a file changes under the open review", async function () {
    if (!process.env.CW_TEST_FAKE_CLAUDE) {
      this.skip();
    }
    // The extension waits for the files to hold still before it asks again.
    this.timeout(120000);
    const extension = vscode.extensions.getExtension("changewalk.changewalk");
    assert.ok(extension, "the changewalk extension is not present");
    const api = (await extension.activate()) as {
      reading(): { path: string; reason?: string; notes?: { line: number; text: string }[] }[] | undefined;
      notesShown(): number;
    };
    assert.ok(api.reading(), "the review of the test before is not open");
    const repo = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    assert.ok(repo, "no folder is open");

    fs.writeFileSync(path.join(repo, "base.txt"), "base changed again\n");
    const again = "The base line changes again here.";
    const note = () => api.reading()?.[0].notes?.[0]?.text;
    for (let waited = 0; waited < 90000 && note() !== again; waited += 500) {
      await new Promise((resolve) => setTimeout(resolve, 500));
    }
    // Only the changed file was asked about; the other keeps its reason.
    assert.equal(note(), again, "the note of the changed file was not written again");
    assert.deepEqual(
      api.reading()?.map((entry) => [entry.path, entry.reason]),
      [
        ["base.txt", "Changes the base line."],
        ["added.txt", "Adds a file."],
      ],
    );
    assert.equal(api.notesShown(), 1, "the new note is not drawn on the diff");
  });
});
