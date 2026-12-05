import { createCompat } from "./sdk.mjs";

const summary = document.getElementById("summary");
const status = document.getElementById("preview-status");
const refreshButton = document.getElementById("refresh-summary");
const closeButton = document.getElementById("close-child");
const MAX_ATTEMPTS = 12;
const RETRY_MS = 250;

let messaging;
let connected = false;
let primary = null;
let attempts = 0;
let awaiting = false;
let timer = null;

function stopRetrying() {
  awaiting = false;
  if (timer !== null) clearTimeout(timer);
  timer = null;
}

function requestSummary() {
  if (!awaiting) return;
  if (attempts === MAX_ATTEMPTS) {
    stopRetrying();
    status.textContent = "The editor did not respond. Use Refresh summary to retry.";
    return;
  }
  attempts += 1;
  try {
    // The module may run before Servo marks this window's document ready.
    if (!connected) {
      messaging.connect();
      connected = true;
    }
    primary = messaging.peers().find(({ role }) => role === "primary")?.id ?? null;
    if (primary !== null) messaging.send(primary, "compat:ready", null);
  } catch (_) {
    // The window may not be ready or the primary may have just detached.
  }
  if (awaiting) timer = setTimeout(requestSummary, RETRY_MS);
}

function refreshSummary() {
  stopRetrying();
  attempts = 0;
  awaiting = true;
  status.textContent = "Requesting the latest summary…";
  requestSummary();
}

closeButton.addEventListener("click", () => {
  const host = window.Draconium?.window;
  if (!host?.close || !host.close().ok) window.close();
});

try {
  messaging = createCompat().windowMessaging;
  const dispose = messaging.onMessage(({ from, topic, data }) => {
    if (topic !== "compat:summary" || from !== primary) return;
    if (data !== null && (!Number.isSafeInteger(data?.characters) ||
        !Number.isSafeInteger(data?.lines) || data.characters < 0 || data.lines < 0 ||
        Object.keys(data).length !== 2)) return;
    stopRetrying();
    summary.textContent = data === null
      ? "No current analysis. Run Analyze in the editor."
      : data.characters + " characters / " + data.lines + " lines";
    status.textContent = "Connected to the editor.";
  });
  refreshButton.addEventListener("click", refreshSummary);
  window.addEventListener("pagehide", () => {
    stopRetrying();
    dispose();
  }, { once: true });
  refreshSummary();
} catch (_) {
  refreshButton.disabled = true;
  status.textContent = "Window messaging is unavailable.";
}
