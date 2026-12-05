# Porting Electron IPC Pattern 2

This is a Windows-first compatibility comparison, not an Electron runtime or a drop-in Node compatibility claim.

- Original: [official Electron IPC Pattern 2](https://github.com/electron/electron/tree/ec6e04945b217e661e38e00daa0a3118077884ac/docs/fiddles/ipc/pattern-2). The [MIT notice](https://github.com/electron/electron/blob/ec6e04945b217e661e38e00daa0a3118077884ac/LICENSE) is included beside the copied files.
- Draconium comparison base: `4eaa9e86f7323a812aceafec6a7be706e74107ce`. The original `renderer.js` is unchanged byte for byte. The HTML only changes the label from “File path” to “File name” and starts the Draconium module bootstrap. Electron's `main.js` and `preload.js` are not needed on this target.
- Electron uses `contextBridge` → `ipcRenderer.invoke("dialog:openFile")` → `ipcMain.handle` → OS picker. Draconium supplies the same narrow `window.electronAPI.openFile()` interface using its existing async dialog bridge and a restricted host with file dialogs enabled. No Node.js or new arbitrary host command is included.
- Both examples select one file without limiting the extension or reading any file contents. Electron returns its absolute path; this port returns the display name only. The host's file capability token is not returned by `electronAPI` or retained by the adapter.
- Cancel returns `undefined` as in the source example. Errors remain rejected rather than silently looking like a cancellation. Window/app lifecycle parity on macOS, save flows, menus, and child windows are out of scope here.

From the repository root:

```sh
node --test tests/electron-ipc-pattern-2.test.mjs
cargo run --locked --manifest-path probes/servo/Cargo.toml --example electron_ipc_pattern_2
```

For a GUI comparison, run Electron's pinned original and the Draconium example on the same Windows machine. Select a file with a Japanese filename (including a non-text file in a second run), check the original shows its path and the port shows only the name, then repeat and cancel. Compare picker modality and usable keyboard focus before and after each action. The mock tests do not verify a native picker or the DOM's coercion of `undefined`.
