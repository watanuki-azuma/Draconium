/* SPDX-License-Identifier: MPL-2.0 */
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createContext, runInContext } from "node:vm";
import { test } from "node:test";

import { installElectronFileBridge } from "../probes/servo/ui/electron-ipc-pattern-2/adapter.mjs";

const source = await readFile(
  new URL("../probes/servo/ui/electron-ipc-pattern-2/renderer.js", import.meta.url),
  "utf8",
);

function mock({ canceled = false, name = "猫.txt" } = {}) {
  const calls = [];
  const output = { innerText: "old" };
  let click;
  const window = {
    Draconium: {
      dialog: {
        openFileAsync(options) {
          calls.push(["open", options]);
          return canceled
            ? { ok: false, error: "cancelled" }
            : { ok: true, data: [{ token: "opaque", name }] };
        },
      },
      files: {
        readTextAsync() {
          assert.fail("The adapter must not read a selected file");
        },
      },
    },
  };
  installElectronFileBridge(window);
  runInContext(source, createContext({
    window,
    document: {
      getElementById(id) {
        if (id === "filePath") return output;
        assert.equal(id, "btn");
        return { addEventListener(type, cb) { assert.equal(type, "click"); click = cb; } };
      },
    },
  }));
  return { output, click, calls, window };
}

test("unchanged Electron renderer presents only the Draconium display name", async () => {
  const { output, click, calls, window } = mock();
  await click();
  assert.equal(output.innerText, "猫.txt");
  assert.deepEqual(calls, [["open", { multiple: false }]]);
  assert.deepEqual(Object.keys(window.electronAPI), ["openFile"]);
});

test("picker cancellation follows upstream undefined return and does not read", async () => {
  const { output, click, calls } = mock({ canceled: true });
  await click();
  assert.equal(output.innerText, undefined);
  assert.deepEqual(calls, [["open", { multiple: false }]]);
});

test("unexpected path-like names are not returned to the renderer", async () => {
  const { output, click } = mock({ name: "C:/private/secret.txt" });
  await assert.rejects(click(), /Expected a file display name/);
  assert.equal(output.innerText, "old");
});
