import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

const root = new URL("../probes/servo/ui/compat/", import.meta.url);
const capturePage = (name) => {
  const html = readFileSync(new URL(name, root), "utf8");
  const elements = new Map([...html.matchAll(/\bid="([^"]+)"/g)].map(([, id]) => [id, {
    value: "", textContent: "", disabled: false, hidden: false, focus() {},
    getBoundingClientRect() { return { left: 14.1, bottom: 20.6 }; },
    listeners: new Map(),
    addEventListener(type, cb) { this.listeners.set(type, cb); },
    fire(type) { return this.listeners.get(type)?.({}); },
  }]));
  const element = (id) => { const e = elements.get(id); assert.ok(e, id); return e; };
  return { element, document: { getElementById: (id) => elements.get(id) ?? null } };
};

const editorPage = capturePage("index.html");
const childPage = capturePage("child.html");
const element = editorPage.element;
const listeners = new Map();
globalThis.window = globalThis;
globalThis.addEventListener = (name, listener) => {
  if (!listeners.has(name)) listeners.set(name, []);
  listeners.get(name).push(listener);
};
globalThis.document = editorPage.document;

const expected = { token: "token-local", text: "opened\nfile", name: "opened.txt" };
const state = { cancelSave: false, save: [], opened: [], menu: [], selected: "analyze", unavailable: false };
const primary = "a".repeat(32);
const child = "b".repeat(32);
const ok = (data) => ({ ok: true, data });
const fail = (error) => ({ ok: false, error });
const desktopListeners = new Map();
const ready = new Set();
const posted = [];
let failConnect = 1;
let hidePrimary = 1;
const messaging = (id) => ({
  connect() {
    if (id === child && failConnect-- > 0) return fail("window_message_document_not_ready");
    ready.add(id);
    return ok(id);
  },
  peers() {
    if (id === child && hidePrimary-- > 0) return ok([]);
    return ok((id === primary && ready.has(child)) ? [{ id: child, role: "child" }]
      : (id === child && ready.has(primary)) ? [{ id: primary, role: "primary" }] : []);
  },
  send(peer, topic, data) {
    assert(ready.has(id) && ready.has(peer));
    posted.push({ from: id, peer, topic, data });
    desktopListeners.get(peer)?.({ from: id, topic, data });
    return ok("queued");
  },
  onMessage(listener) {
    desktopListeners.set(id, listener);
    return () => desktopListeners.delete(id);
  },
});
let analyzeCalls = 0;
globalThis.Draconium = {
  invokeAsync(channel, payload) {
    assert.equal(channel, "compat:analyze");
    analyzeCalls += 1;
    const [text] = JSON.parse(payload);
    return Promise.resolve(ok(JSON.stringify({ characters: [...text].length, lines: text.split("\n").length })));
  },
  dialog: {
    openFileAsync: async () => ok([{ token: expected.token, name: expected.name, size: expected.text.length }]),
    saveTextFileAsync: async (request) => {
      state.save.push(request);
      return state.cancelSave ? fail("cancelled") : ok("saved");
    },
  },
  files: { readTextAsync: async (token) => { assert.equal(token, expected.token); return ok(expected.text); } },
  window: { openChildAsync: async (request) => { state.opened.push(request); return ok("opened"); } },
  menu: {
    popup: async (items, position) => {
      state.menu.push({ items, position });
      return state.unavailable ? fail("native application menus are not supported on this OS") : ok(state.selected);
    },
  },
  windowMessaging: messaging(primary),
};

await import(new URL("app.mjs", root));
assert.equal(element("editor").disabled, false);
await element("open").fire("click");
assert.equal(element("editor").value, expected.text);
assert.equal(element("filename").textContent, expected.name);
await element("native-menu").fire("click");
assert.equal(analyzeCalls, 1);
assert.deepEqual(state.menu[0].position, { x: 14, y: 21 });
assert.equal(element("analysis").textContent, "11 characters / 2 lines");
state.selected = null;
await element("native-menu").fire("click");
assert.equal(analyzeCalls, 1);
state.unavailable = true;
await element("native-menu").fire("click");
assert.match(element("status").textContent, /Use the toolbar/);
await element("analyze").fire("click");
assert.equal(analyzeCalls, 2);
await element("preview").fire("click");
assert.equal(state.opened[0].url, "dn://app/compat/child.html");

const realSetTimeout = globalThis.setTimeout;
const realClearTimeout = globalThis.clearTimeout;
let nextTimer = 1;
const timers = new Map();
globalThis.setTimeout = (fn) => { const id = nextTimer++; timers.set(id, fn); return id; };
globalThis.clearTimeout = (id) => timers.delete(id);
try {
  globalThis.document = childPage.document;
  globalThis.Draconium = { windowMessaging: messaging(child) };
  await import(new URL("child.mjs", root));
  assert.match(childPage.element("preview-status").textContent, /Requesting/);
  assert.equal(posted.length, 0, "initial child document was not ready");
  function tick() {
    const [id, fn] = timers.entries().next().value;
    timers.delete(id);
    fn();
  }
  tick();
  assert.equal(posted.length, 0, "connected child has not yet discovered the primary");
  tick();
  assert.deepEqual(posted, [
    { from: child, peer: primary, topic: "compat:ready", data: null },
    { from: primary, peer: child, topic: "compat:summary", data: { characters: 11, lines: 2 } },
  ]);
  assert.equal(childPage.element("summary").textContent, "11 characters / 2 lines");
  assert.equal(timers.size, 0);
  element("editor").value = "unsaved";
  element("editor").fire("input");
  assert.deepEqual(posted.at(-1), { from: primary, peer: child, topic: "compat:summary", data: null });
  assert.match(childPage.element("summary").textContent, /No current analysis/);
  await element("analyze").fire("click");
  assert.equal(childPage.element("summary").textContent, "7 characters / 1 lines");
  desktopListeners.get(child)({ from: "c".repeat(32), topic: "compat:summary", data: null });
  assert.equal(childPage.element("summary").textContent, "7 characters / 1 lines");
  childPage.element("refresh-summary").fire("click");
  assert.equal(posted.at(-1).data.characters, 7);
  ready.delete(primary);
  childPage.element("refresh-summary").fire("click");
  let retries = 0;
  while (timers.size && retries++ < 20) tick();
  assert(retries <= 12 && timers.size === 0, "connection retries must be bounded");
  assert.match(childPage.element("preview-status").textContent, /did not respond/);
} finally {
  for (const listener of listeners.get("pagehide") ?? []) listener();
  globalThis.setTimeout = realSetTimeout;
  globalThis.clearTimeout = realClearTimeout;
}

const decision = globalThis.__draconiumBeforeCloseAsync("quit");
element("decision-cancel").fire("click");
assert.equal(await decision, false);
state.cancelSave = true;
const canceledSave = globalThis.__draconiumBeforeCloseAsync("quit");
await element("decision-save").fire("click");
assert.equal(await canceledSave, false);
assert.equal(element("dirty").textContent, "Unsaved changes");
state.cancelSave = false;
const successfulSave = globalThis.__draconiumBeforeCloseAsync("quit");
await element("decision-save").fire("click");
assert.equal(await successfulSave, true);
assert.equal(state.save.at(-1).text, "unsaved");
assert.equal(element("dirty").textContent, "Unchanged");
console.log("UI + actual SDK + mocked host: editor, native menu and fallback, preview IPC, and save guard passed");
