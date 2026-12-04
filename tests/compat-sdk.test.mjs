/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

import assert from "node:assert/strict";
import test from "node:test";
import { CompatError, createCompat } from "../probes/servo/ui/compat/sdk.mjs";

const ok = data => ({ ok: true, data });
const rejected = error => ({ ok: false, error });

test("invoke uses Draconium's JSON-array argument protocol and parses JSON strings", async () => {
  const sdk = createCompat({
    async invokeAsync(channel, payload) {
      assert.equal(channel, "memo.echo");
      assert.equal(payload, '[{"note":"こんにちは"},null]');
      return ok('{"preview":"こんにちは","size":5}');
    },
  });
  assert.deepEqual(await sdk.ipcRenderer.invoke("memo.echo", { note: "こんにちは" }, null), {
    preview: "こんにちは", size: 5,
  });
});

test("invoke distinguishes host rejection, malformed JSON and bad input", async () => {
  let replies = 0;
  const sdk = createCompat({
    async invokeAsync() {
      replies++;
      return replies === 1 ? rejected("channel is not permitted") : ok("not JSON");
    },
  });
  await assert.rejects(sdk.ipcRenderer.invoke("memo.denied"), {
    name: "CompatError", code: "HOST_ERROR", operation: "ipcRenderer.invoke", message: "channel is not permitted",
  });
  await assert.rejects(sdk.ipcRenderer.invoke("memo.invalid"), { code: "INVALID_REPLY" });
  await assert.rejects(sdk.ipcRenderer.invoke("dn-window:close"), { code: "INVALID_ARGUMENT" });
  const cyclic = {};
  cyclic.self = cyclic;
  await assert.rejects(sdk.ipcRenderer.invoke("memo.echo", cyclic), { code: "INVALID_ARGUMENT" });
  assert.equal(replies, 2);
});

test("openTextFile consumes the picker token and returns only name and raw text", async () => {
  const calls = [];
  const sdk = createCompat({
    dialog: {
      async openFileAsync(options) {
        calls.push(options);
        return ok([{ token: "opaque-token", name: "memo.md", size: 9 }]);
      },
    },
    files: {
      async readTextAsync(token) {
        calls.push(token);
        return ok('{"raw":1}');
      },
    },
  });
  assert.deepEqual(await sdk.dialog.openTextFile({ extensions: ["md"] }), {
    canceled: false, name: "memo.md", text: '{"raw":1}',
  });
  assert.deepEqual(calls, [{ extensions: ["md"], multiple: false }, "opaque-token"]);
});

test("openTextFile preserves cancellation and rejects protocol or host failures", async () => {
  let picked = rejected("cancelled");
  let read = rejected("non-UTF-8 file");
  const sdk = createCompat({
    dialog: { async openFileAsync() { return picked; } },
    files: { async readTextAsync() { return read; } },
  });
  assert.deepEqual(await sdk.dialog.openTextFile(), { canceled: true });
  picked = ok([]);
  await assert.rejects(sdk.dialog.openTextFile(), { code: "INVALID_REPLY" });
  picked = ok([{ token: "opaque-token", name: "memo.md", size: 9 }]);
  await assert.rejects(sdk.dialog.openTextFile(), { code: "HOST_ERROR", message: "non-UTF-8 file" });
  read = rejected("cancelled");
  assert.deepEqual(await sdk.dialog.openTextFile(), { canceled: true });
});

test("saveTextFile drops the native basename reply and distinguishes cancel from failure", async () => {
  let reply = ok("memo.txt");
  const sdk = createCompat({
    dialog: {
      async saveTextFileAsync(options) {
        assert.deepEqual(options, { name: "memo.txt", text: "" });
        return reply;
      },
    },
  });
  const save = () => sdk.dialog.saveTextFile({ name: "memo.txt", text: "" });
  assert.deepEqual(await save(), { canceled: false });
  reply = rejected("cancelled");
  assert.deepEqual(await save(), { canceled: true });
  reply = rejected("write failed");
  await assert.rejects(save(), { code: "HOST_ERROR", message: "write failed" });
});

test("openChild awaits Draconium's real creation acknowledgment and forwards narrow options", async () => {
  let reply = ok("opened");
  const sdk = createCompat({
    window: {
      async openChildAsync(options) {
        assert.deepEqual(options, { url: "dn://app/preview.html", title: "Preview", width: 480, height: 320 });
        return reply;
      },
    },
  });
  const open = () => sdk.windows.openChild({
    url: "dn://app/preview.html", title: "Preview", width: 480, height: 320, nodeIntegration: true,
  });
  assert.equal(await open(), undefined);
  reply = ok("queued");
  await assert.rejects(open(), { code: "INVALID_REPLY" });
  reply = rejected("child window limit");
  await assert.rejects(open(), { code: "HOST_ERROR" });
});

test("lifecycle hook passes actual reason and disposes without resurrecting callbacks", async () => {
  const key = "__draconiumBeforeCloseAsync";
  const base = () => true;
  const target = { [key]: base };
  const sdk = createCompat({}, target);
  const reasons = [];
  const disposeFirst = sdk.lifecycle.setBeforeClose(() => true);
  const disposeSecond = sdk.lifecycle.setBeforeClose(async reason => {
    reasons.push(reason);
    return false;
  });
  disposeFirst();
  assert.equal(await target[key]("reload"), false);
  assert.deepEqual(reasons, ["reload"]);
  disposeSecond();
  disposeSecond();
  assert.equal(target[key], base);
});

test("lifecycle without a former hook deletes only its own property", () => {
  const key = "__draconiumBeforeCloseAsync";
  const target = {};
  const sdk = createCompat({}, target);
  let dispose = sdk.lifecycle.setBeforeClose(() => false);
  assert.equal(target[key]("close"), false);
  dispose();
  assert.equal(Object.hasOwn(target, key), false);
  dispose = sdk.lifecycle.setBeforeClose(() => false);
  const other = () => true;
  target[key] = other;
  dispose();
  assert.equal(target[key], other);
  assert.throws(() => sdk.lifecycle.setBeforeClose(null), TypeError);
});

test("unavailable bridge and asynchronous transport failure are structured", async () => {
  assert.throws(() => createCompat(null), { code: "BRIDGE_UNAVAILABLE", operation: "createCompat" });
  const original = new Error("transport gone");
  const sdk = createCompat({ invokeAsync: () => Promise.reject(original) });
  await assert.rejects(sdk.ipcRenderer.invoke("memo.read"), error => (
    error instanceof CompatError && error.code === "BRIDGE_FAILURE" && error.cause === original
  ));
});

test("window messaging connects, enumerates peers, sends raw JSON and unsubscribes", () => {
  const me = "0".repeat(32);
  const peer = "1".repeat(32);
  const sent = [];
  const listeners = new Set();
  let disposals = 0;
  const native = {
    connect() {
      assert.equal(this, native);
      return ok(me);
    },
    peers() { return ok([{ id: peer, role: "child" }]); },
    send(...args) {
      sent.push(args);
      return ok("queued");
    },
    onMessage(listener) {
      listeners.add(listener);
      return () => {
        disposals++;
        listeners.delete(listener);
      };
    },
  };
  const sdk = createCompat({ windowMessaging: native });
  assert.equal(sdk.windowMessaging.connect(), me);
  assert.deepEqual(sdk.windowMessaging.peers(), [{ id: peer, role: "child" }]);
  assert.equal(sdk.windowMessaging.send(peer, "memo.note", { title: "新規" }), undefined);
  assert.deepEqual(sent, [[peer, "memo.note", { title: "新規" }]]);
  const received = [];
  const unsubscribe = sdk.windowMessaging.onMessage(message => received.push(message));
  for (const listener of listeners) listener({ from: peer, topic: "memo.note", data: { title: "新規" } });
  unsubscribe();
  unsubscribe();
  assert.equal(disposals, 1);
  assert.equal(listeners.size, 0);
  assert.deepEqual(received, [{ from: peer, topic: "memo.note", data: { title: "新規" } }]);
});

test("not-ready and failed window-message acknowledgments stay structured", () => {
  const sdk = createCompat({
    windowMessaging: {
      connect() { return rejected("window_message_document_not_ready"); },
      peers() { return ok([{ id: "ignored", role: "sibling" }]); },
      send() { return rejected("window_message_peer_unavailable"); },
    },
  });
  assert.throws(() => sdk.windowMessaging.connect(), {
    code: "HOST_ERROR", operation: "windowMessaging.connect", message: "window_message_document_not_ready",
  });
  assert.throws(() => sdk.windowMessaging.peers(), { code: "INVALID_REPLY" });
  assert.throws(() => sdk.windowMessaging.send("peer", "memo.note", null), {
    code: "HOST_ERROR", message: "window_message_peer_unavailable",
  });
  assert.throws(() => sdk.windowMessaging.onMessage(null), { code: "INVALID_ARGUMENT" });
});

test("menu forwards descriptor and coordinates and keeps native cancellation distinct", async () => {
  const items = [{ id: "save", label: "Save" }, { type: "separator" }, {
    label: "View", submenu: [{ id: "preview", label: "Preview", checked: true }],
  }];
  const position = { x: 20, y: 40 };
  let reply = ok("save");
  const sdk = createCompat({
    menu: {
      async popup(popupItems, at) {
        assert.deepEqual(popupItems, items);
        assert.deepEqual(at, position);
        return reply;
      },
    },
  });
  const popup = () => sdk.menu.popup(items, position);
  assert.equal(await popup(), "save");
  reply = ok(null);
  assert.equal(await popup(), null);
  reply = rejected("Native menus are unsupported on this platform");
  await assert.rejects(popup(), { code: "HOST_ERROR", message: "Native menus are unsupported on this platform" });
  reply = ok({ selected: "save" });
  await assert.rejects(popup(), { code: "INVALID_REPLY" });
});

test("older bridges can be wrapped without window messaging or menu methods", async () => {
  const sdk = createCompat({ invokeAsync: async () => ok("null") });
  assert.equal(await sdk.ipcRenderer.invoke("memo.read"), null);
  assert.throws(() => sdk.windowMessaging.connect(), {
    code: "BRIDGE_UNAVAILABLE", operation: "windowMessaging.connect",
  });
  await assert.rejects(sdk.menu.popup([], { x: 0, y: 0 }), {
    code: "BRIDGE_UNAVAILABLE", operation: "menu.popup",
  });
});
