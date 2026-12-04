# Electron-like compatibility prototype

This opt-in example demonstrates a renderer-facing adapter backed by
a Rust/Servo desktop host. It does not run Electron main/preload code,
model a separate preload realm, or permit untrusted pages to use OS
APIs. It does not change the default showcase, Files by Draco, or the
shared host API.

## Try it

In GitHub Actions, open a successful **Compatibility Editor Windows Preview** run for
the prototype branch and download the `compat-editor-windows-x64`
artifact. Extract the archive, check the SHA-256 against
`SHA256SUMS.txt`, then run `compat_editor.exe`. This is a CI preview,
not a signed installer or a published release.

To build from a checkout based on the Servo integration in #25, use
the existing Servo build prerequisites:

```sh
cargo run --locked --manifest-path probes/servo/Cargo.toml --example compat_editor
```

1. Open a local text file, edit it, and choose **Analyze**. The Rust
   host returns Unicode scalar and logical line counts for up to 64 KiB
   of UTF-8 text.
2. Open **Summary preview** and analyze again. The second window shows
   the counts from the main window and supports refreshing. It never
   receives the text, filesystem path, or picker token.
3. Try **Native menu** with the editor focused on Windows. On an
   unsupported OS or if the menu is unavailable, the editor toolbar
   remains usable.
4. Edit the document, try closing or reloading, and try all three
   choices: save, discard, and cancel. Canceling the OS save picker
   or failing to save must leave the document open and dirty.

## Adapter surface

| Electron-side pattern | Prototype equivalent |
| --- | --- |
| Renderer `ipcRenderer.invoke` and main `ipcMain.handle` | `createCompat().ipcRenderer.invoke(channel, ...args)` and an allowlisted Rust `HostHandler` |
| Dialog and Node file I/O | `dialog.openTextFile` / `dialog.saveTextFile` with a native user-selected file; JS never receives an arbitrary local path |
| Main-created secondary window | `windows.openChild` and explicit, topic-allowlisted `windowMessaging`; no cross-process IPC |
| Native menu popup | `menu.popup` returning the selected item ID or null; no application menu bar |
| Async quit/close control | `lifecycle.setBeforeClose`; resolve true to allow, false to keep the window |

The sample permits `compat:analyze` in the primary window only.
The child does not get app commands or file dialogs. The host only
allows `compat:ready` and `compat:summary` as window-message topics.
The editor only sends its summary to a currently registered child.

The ESM adapter and TypeScript declarations can be copied into a
trusted app or packed locally. The package is private and is not
published to npm:

```sh
npm pack ./probes/servo/ui/compat
```

The sample is a representative editor, not a port of a third-party
Electron app. There is no drop-in `require('electron')` replacement,
Node runtime, generic `BrowserWindow` API, or arbitrary navigation.

## Checks

```sh
node --test tests/compat-sdk.test.mjs tests/compat-editor-ui.test.mjs
cargo test --locked --manifest-path probes/servo/Cargo.toml --example compat_editor
```

The JS suite uses a mock Draconium transport; it does not open OS
windows or dialogs. The Rust tests check the analyzer input/response.
A built executable alone does not establish that Windows GUI, menu
DPI, and close behavior pass the manual checks above.
