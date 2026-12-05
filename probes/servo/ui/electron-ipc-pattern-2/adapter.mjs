/* SPDX-License-Identifier: MPL-2.0 */

// Draconium's async dialog bridge already manages subscription and reply decoding.
export function installElectronFileBridge(target = globalThis) {
  const bridge = target.Draconium;
  if (typeof bridge?.dialog?.openFileAsync !== "function") {
    throw new Error("Draconium's async file picker is unavailable");
  }
  Object.defineProperty(target, "electronAPI", {
    value: Object.freeze({
      async openFile() {
        const reply = await bridge.dialog.openFileAsync({ multiple: false });
        if (reply?.ok === false && reply.error === "cancelled") return undefined;
        const name = reply?.ok === true && Array.isArray(reply.data) && reply.data.length === 1
          ? reply.data[0]?.name : null;
        // Return neither a path nor the host's temporary file capability token.
        if (typeof name !== "string" || !name || /[\\/:]/u.test(name)) {
          throw new Error("Expected a file display name");
        }
        return name;
      },
    }),
  });
}
