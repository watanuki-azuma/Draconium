import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
const root = new URL("../probes/servo/ui/compat/", import.meta.url);
const html = readFileSync(new URL("index.html", root), "utf8");
const elements = new Map([...html.matchAll(/\bid="([^"]+)"/g)].map(([,id]) => [id, {
  value: "", textContent: "", disabled: false, hidden: false, focus() {},
  listeners: new Map(),
  addEventListener(type, cb) { this.listeners.set(type, cb); },
  fire(type) { return this.listeners.get(type)?.({}); },
}]));
const element = name => { const e = elements.get(name); assert.ok(e, name); return e; };
const doc = { getElementById(name) { return elements.get(name) ?? null; } };
const listeners = new Map();
globalThis.window = globalThis;
globalThis.addEventListener = (name, listener) => listeners.set(name, listener);
globalThis.document = doc;
const expected = { token:"token-local",text:"opened\nfile",name:"opened.txt" };
const state = { cancelSave:false, save:[], opened:[] };
const ok = data => ({ok:true,data});
globalThis.Draconium = {
 invokeAsync(channel, payload) {
  assert.equal(channel, "compat:analyze");
  const [text] = JSON.parse(payload);
  return Promise.resolve(ok(JSON.stringify({characters:[...text].length, lines:text.split("\n").length})));
 },
 dialog:{
  openFileAsync: async () => ok([{token:expected.token,name:expected.name,size:expected.text.length}]),
  saveTextFileAsync: async request => {
    state.save.push(request);
    return state.cancelSave ? {ok:false,error:"cancelled"} : ok("saved");
  },
 },
 files:{ readTextAsync: async token => { assert.equal(token,expected.token); return ok(expected.text); } },
 window:{ openChildAsync: async request => { state.opened.push(request);return ok("opened"); } },
};
await import(new URL("app.mjs", root));
assert.equal(element("editor").disabled,false);
await element("open").fire("click");
assert.equal(element("editor").value,expected.text);
assert.equal(element("filename").textContent,expected.name);
await element("analyze").fire("click");
assert.equal(element("analysis").textContent,"11 characters / 2 lines");
await element("about").fire("click");
assert.equal(state.opened[0].url,"dn://app/compat/child.html");
element("editor").value="unsaved";
element("editor").fire("input");
const decision = globalThis.__draconiumBeforeCloseAsync("quit");
element("decision-cancel").fire("click");
assert.equal(await decision,false);
state.cancelSave=true;
const canceledSave=globalThis.__draconiumBeforeCloseAsync("quit");
await element("decision-save").fire("click");
assert.equal(await canceledSave,false);
assert.equal(element("dirty").textContent,"Unsaved changes");
state.cancelSave=false;
const successfulSave=globalThis.__draconiumBeforeCloseAsync("quit");
await element("decision-save").fire("click");
assert.equal(await successfulSave,true);
assert.equal(state.save.at(-1).text,"unsaved");
assert.equal(element("dirty").textContent,"Unchanged");
console.log("UI + actual SDK + mocked native bridge: open, analyze, child request, close cancel, save cancel, save success passed");
