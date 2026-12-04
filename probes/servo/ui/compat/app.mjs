import { createCompat } from "./sdk.mjs";

const byId = (id) => document.getElementById(id);
const editor = byId("editor");
const filename = byId("filename");
const dirtyState = byId("dirty");
const status = byId("status");
const analysis = byId("analysis");
const openButton = byId("open");
const saveButton = byId("save");
const analyzeButton = byId("analyze");
const previewButton = byId("preview");
const menuButton = byId("native-menu");
const decisionPanel = byId("decision");
const decisionDetail = byId("decision-detail");
const decisionSave = byId("decision-save");
const decisionDiscard = byId("decision-discard");
const decisionCancel = byId("decision-cancel");
const tools = [openButton, saveButton, analyzeButton, menuButton, previewButton];
const choices = [decisionSave, decisionDiscard, decisionCancel];
const noAnalysis = "Run Analyze to count characters and lines.";
const summarySubscribers = new Set();
const menuItems = [
  { id: "open", label: "Open…" },
  { id: "save", label: "Save…" },
  { type: "separator" },
  { label: "Analysis", submenu: [
    { id: "analyze", label: "Analyze" },
    { id: "preview", label: "Open summary preview" },
  ] },
];

let compat;
let currentName = "untitled.txt";
let cleanText = "";
let savedSource = "";
let busy = false;
let decision = null;
let lifecycleApproved = false;
let currentSummary = null;

const isDirty = () => editor.value !== cleanText;
const say = (message) => { status.textContent = message; };
const errorText = (error) => error instanceof Error ? error.message : String(error);

function render() {
  filename.textContent = currentName;
  dirtyState.textContent = isDirty() ? "Unsaved changes" : "Unchanged";
  editor.disabled = !compat || busy || decision !== null || lifecycleApproved;
  for (const button of tools) button.disabled = editor.disabled;
  decisionPanel.hidden = decision === null;
  for (const button of choices) button.disabled = busy;
  // Cancellation stays available if a close attempt expires while a save dialog is open.
  decisionCancel.disabled = false;
}

function sendSummary(peer) {
  try {
    compat.windowMessaging.send(peer, "compat:summary", currentSummary);
  } catch (_) {
    // A preview may close or reload between listing it and sending.
    summarySubscribers.delete(peer);
  }
}

function setSummary(summary) {
  currentSummary = summary;
  if (!summarySubscribers.size) return;
  try {
    const currentPeers = new Set(compat.windowMessaging.peers()
      .filter(({ role }) => role === "child").map(({ id }) => id));
    for (const peer of summarySubscribers) {
      if (currentPeers.has(peer)) sendSummary(peer);
      else summarySubscribers.delete(peer);
    }
  } catch (_) {
    // IPC failure should never disrupt editing or the local analysis.
  }
}

async function save() {
  if (busy || lifecycleApproved) return false;
  const snapshot = editor.value;
  busy = true;
  render();
  try {
    const keepCrlf = savedSource.includes("\r\n") && !/[\r\n]/.test(savedSource.replaceAll("\r\n", ""));
    const text = snapshot === cleanText ? savedSource : (keepCrlf ? snapshot.replaceAll("\n", "\r\n") : snapshot);
    const reply = await compat.dialog.saveTextFile({ name: currentName, text });
    if (reply?.canceled === true) {
      say("Save canceled. Changes are still in the editor.");
      return false;
    }
    if (reply?.canceled !== false) throw new Error("Host did not confirm the save.");
    cleanText = snapshot;
    savedSource = text;
    say("Saved.");
    return true;
  } catch (error) {
    say("Could not save. " + errorText(error));
    return false;
  } finally {
    busy = false;
    render();
  }
}

function ask(reason, lifecycle) {
  if (decision || busy) return Promise.resolve(false);
  return new Promise((resolve) => {
    decision = { lifecycle, resolve };
    decisionDetail.textContent = "Save changes before " + reason + "?";
    render();
    decisionCancel.focus();
  });
}

function settle(pending, allow) {
  if (decision !== pending) return;
  decision = null;
  lifecycleApproved = pending.lifecycle && allow;
  render();
  if (!allow && !busy) editor.focus();
  pending.resolve(allow);
}

decisionCancel.addEventListener("click", () => {
  if (!decision) return;
  say("Action canceled. Changes remain in the editor.");
  settle(decision, false);
});
decisionDiscard.addEventListener("click", () => {
  if (!busy && decision) settle(decision, true);
});
decisionSave.addEventListener("click", async () => {
  const pending = decision;
  if (!pending || busy) return;
  const saved = await save();
  // A close timeout or canceled action must never authorize a later close.
  settle(pending, saved);
});
decisionPanel.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    event.preventDefault();
    decisionCancel.click();
  }
});

window.addEventListener("draconium:lifecycle-cancelled", () => {
  if (!decision?.lifecycle && !lifecycleApproved) return;
  say("The close or reload request did not complete. The editor is still open.");
  if (decision?.lifecycle) settle(decision, false);
  else {
    lifecycleApproved = false;
    render();
    editor.focus();
  }
});

editor.addEventListener("input", () => {
  analysis.textContent = noAnalysis;
  setSummary(null);
  render();
});

async function openFile() {
  if (busy || decision || lifecycleApproved) return;
  if (isDirty() && !await ask("opening another file", false)) return;
  busy = true;
  render();
  try {
    const reply = await compat.dialog.openTextFile();
    if (reply?.canceled === true) {
      say("Open canceled. The current document is unchanged.");
      return;
    }
    if (reply?.canceled !== false || typeof reply.text !== "string") {
      throw new Error("Host did not return text.");
    }
    currentName = typeof reply.name === "string" && reply.name ? reply.name : "untitled.txt";
    savedSource = reply.text;
    editor.value = savedSource;
    cleanText = editor.value;
    analysis.textContent = noAnalysis;
    setSummary(null);
    say("Opened " + currentName + ".");
  } catch (error) {
    say("Could not open file. " + errorText(error));
  } finally {
    busy = false;
    render();
    editor.focus();
  }
}

function saveFile() {
  if (!decision) return save();
}

async function analyzeFile() {
  if (busy || decision || lifecycleApproved) return;
  busy = true;
  render();
  analysis.textContent = "Counting…";
  try {
    if (new TextEncoder().encode(editor.value).length > 64 * 1024) {
      throw new Error("Analyze supports up to 64 KiB of UTF-8 text.");
    }
    const result = await compat.ipcRenderer.invoke("compat:analyze", editor.value);
    if (!Number.isSafeInteger(result?.characters) || !Number.isSafeInteger(result?.lines)
        || result.characters < 0 || result.lines < 0) {
      throw new Error("Host returned an invalid count.");
    }
    const summary = { characters: result.characters, lines: result.lines };
    analysis.textContent = summary.characters + " characters / " + summary.lines + " lines";
    setSummary(summary);
    say("Analysis complete.");
  } catch (error) {
    analysis.textContent = noAnalysis;
    setSummary(null);
    say("Could not analyze. " + errorText(error));
  } finally {
    busy = false;
    render();
  }
}

async function openPreview() {
  if (busy || decision || lifecycleApproved) return;
  busy = true;
  render();
  try {
    // Connect the primary before the child can request a snapshot.
    compat.windowMessaging.connect();
    await compat.windows.openChild({
      url: "dn://app/compat/child.html",
      title: "Document Summary Preview",
      width: 520,
      height: 380,
    });
    say("Summary preview opened.");
  } catch (error) {
    say("Could not open the summary preview. " + errorText(error));
  } finally {
    busy = false;
    render();
  }
}

async function showNativeMenu() {
  if (busy || decision || lifecycleApproved) return;
  // Use the button as the anchor for both pointer and keyboard activation.
  const anchor = menuButton.getBoundingClientRect();
  let selected;
  busy = true;
  render();
  try {
    selected = await compat.menu.popup(menuItems, {
      x: Math.max(0, Math.round(anchor.left)),
      y: Math.max(0, Math.round(anchor.bottom)),
    });
  } catch (error) {
    say("Native menu unavailable. Use the toolbar. " + errorText(error));
    return;
  } finally {
    busy = false;
    render();
  }
  switch (selected) {
    case "open": await openFile(); break;
    case "save": await saveFile(); break;
    case "analyze": await analyzeFile(); break;
    case "preview": await openPreview(); break;
  }
}

openButton.addEventListener("click", openFile);
saveButton.addEventListener("click", saveFile);
analyzeButton.addEventListener("click", analyzeFile);
previewButton.addEventListener("click", openPreview);
menuButton.addEventListener("click", showNativeMenu);

try {
  compat = createCompat();
  const disposeMessages = compat.windowMessaging.onMessage(({ from, topic, data }) => {
    if (topic !== "compat:ready" || data !== null) return;
    try {
      const isChild = compat.windowMessaging.peers()
        .some(({ id, role }) => id === from && role === "child");
      if (!isChild) return;
      summarySubscribers.add(from);
      sendSummary(from);
    } catch (_) {
      // The child can retry if it requested data while either window was loading.
    }
  });
  window.addEventListener("pagehide", disposeMessages, { once: true });
  compat.lifecycle.setBeforeClose((reason) => {
    if (busy || decision || lifecycleApproved) {
      if (!decision && !lifecycleApproved) say("Finish the current document action before trying again.");
      return false;
    }
    if (!isDirty()) {
      lifecycleApproved = true;
      render();
      return true;
    }
    return ask(reason === "reload" || reason === "hard-reload" ? "reloading" : "closing", true);
  });
  say("Ready.");
  render();
} catch (error) {
  compat = null;
  say("The Draconium bridge could not start. " + errorText(error));
  render();
}
