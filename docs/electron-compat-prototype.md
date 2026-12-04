# Electron-like compatibility prototype

This opt-in prototype shows a small renderer-facing API and a separate
Rust host. It does not implement Electron, run Electron's main/preload
code, or provide context isolation. Only trusted embedded pages are
in scope. The prototype does not change the default showcase binary,
the shared host API, Files by Draco, or any published package.

## Run

Use a checkout based on Draconium's Servo 0.9 integration (#25) and
the same toolchain and system dependencies as the existing Servo probe.

```sh
cargo run --locked --manifest-path probes/servo/Cargo.toml --example compat_editor
```

The editor opens a local text file through an OS picker, sends a small
text payload to Rust for character/line counts, can open a separate
about window, and lets the user save, discard, or stay when attempting
to close or reload a changed document. Save uses a native picker each
time, including on close. The child has no app-command allowlist.
File picker tokens stay in the SDK; the UI receives the file's display
name and text, not an arbitrary filesystem interface.

## Porting shape and limits

| Electron-side pattern | Prototype equivalent |
| --- | --- |
| Renderer `ipcRenderer.invoke` / main `ipcMain.handle` | `createCompat().ipcRenderer.invoke(channel, ...args)` / allowlisted Rust `HostHandler` |
| Main-side file dialogs plus Node file reads/writes | Renderer adapter's `openTextFile` / `saveTextFile`; user chooses each file |
| Main-side `BrowserWindow` | Host-managed child via `windows.openChild`; no general `BrowserWindow` API |
| Close/quit handling with async persistence | `lifecycle.setBeforeClose`; return true to allow close, false to stay |

The ESM adapter and its TypeScript declarations live in
`probes/servo/ui/compat/`. The sample is deliberately a representative
editor, not a port of a third-party Electron program. No event-channel
compatibility, Node.js support, or arbitrary window navigation is implied.
Text analysis accepts up to 64 KiB of decoded UTF-8.

## Checks

```sh
node --test tests/compat-sdk.test.mjs tests/compat-editor-ui.test.mjs
```

These tests use a fake Draconium transport and check SDK envelopes and
the renderer workflow; they do not open real windows or file dialogs.
For a native smoke check, open a text file, analyze it, open the about
window, edit text, and verify canceling both close and the save picker
keeps edits. Then save successfully and confirm that close proceeds.
