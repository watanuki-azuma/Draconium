"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const source = fs.readFileSync(process.argv[2], "utf8").replace(
  "__DN_SESSION_TOKEN__", '"test-session-token"',
);

function documentWithEntropy(byte) {
  const requests = [];
  const events = new Map();
  const window = {
    crypto: { getRandomValues: (buffer) => buffer.fill(byte) },
    prompt(tag, payload) {
      requests.push({ tag, payload });
      return "ok:queued";
    },
    addEventListener: (name, handler) => events.set(name, handler),
  };
  vm.runInNewContext(source, { window });
  return { window, requests, events };
}

function callId(request) {
  const match = request.tag.match(/:dn-(?:app|window)-async:([a-f0-9]{32}\.\d+):/);
  assert.ok(match);
  return match[1];
}

async function main() {
  const oldPage = documentWithEntropy(0x12);
  const newPage = documentWithEntropy(0x34);
  const oldReply = oldPage.window.Draconium.invokeAsync("load", "");
  const newReply = newPage.window.Draconium.invokeAsync("load", "");
  const oldId = callId(oldPage.requests[0]);
  const newId = callId(newPage.requests[0]);
  assert.ok(oldId.endsWith(".1") && newId.endsWith(".1"));
  assert.notEqual(oldId, newId);
  newPage.window.__draconiumResolveAsync(oldId, true, "old result", false);
  newPage.window.__draconiumResolveAsync(newId, true, "new result", false);
  assert.equal((await newReply).data, "new result");
  oldPage.events.get("pagehide")();
  assert.equal((await oldReply).error, "cancelled");

  const messages = [];
  newPage.window.Draconium.windowMessaging.onMessage((event) => messages.push(event.data));
  newPage.window.__draconiumReceiveWindowMessage(oldId.split(".")[0], "peer", "topic", "1");
  newPage.window.__draconiumReceiveWindowMessage(newId.split(".")[0], "peer", "topic", "2");
  assert.deepEqual(messages, [2]);

  const queue = documentWithEntropy(0x56);
  const pending = Array.from({ length: 32 }, () => queue.window.Draconium.invokeAsync("load", ""));
  assert.equal((await queue.window.Draconium.invokeAsync("load", "")).ok, false);
  assert.equal(queue.requests.length, 32);
  queue.window.__draconiumResolveAsync(callId(queue.requests[0]), true, "done", false);
  assert.equal((await pending[0]).data, "done");
  const admitted = queue.window.Draconium.invokeAsync("load", "");
  assert.equal(queue.requests.length, 33);
  queue.events.get("pagehide")();
  for (const reply of [...pending.slice(1), admitted]) {
    assert.equal((await reply).error, "cancelled");
  }
}

const timeout = setTimeout(() => {
  console.error("Preload verification did not settle its requests");
  process.exitCode = 1;
}, 3000);
main()
  .catch((error) => {
    console.error(error);
    process.exitCode = 1;
  })
  .finally(() => clearTimeout(timeout));
