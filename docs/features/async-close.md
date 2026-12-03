# Asynchronous close and reload guards

Opt in from Rust with `HostConfig::new(title, url).with_async_close(true)`.
In the trusted top-level page, register the hook before enabling editing:

```js
window.__draconiumBeforeCloseAsync = async (reason) => {
    if (!documentNeedsSaving()) return true;
    try {
        await saveDocumentAndWaitForCompletion();
        return true;
    } catch (error) {
        showSaveError(error);
        return false;
    }
};
```

The hook receives `"close"` (individual child window), `"quit"`
(primary window or tray quit), `"reload"`, or `"hard-reload"`.
Return or resolve to exactly `true` to proceed. A thrown/rejected promise,
any other result, a document change, or a 30-second timeout leaves the
window open without reloading. The host does not retry or force-close.
The UI should display save progress/errors and avoid accepting additional
edits while a quit decision it has approved is still pending. Listen for
`draconium:lifecycle-cancelled` on `window` to restore editing if the attempt
is cancelled in the same live document; `event.detail.reason` identifies the action.

The main and existing child pages are asked on app quit; one veto keeps the
app running. A close/reload posted while a guard is running is coalesced, not
queued behind it. A fresh quit request can be made once a pending individual
close or reload has finished. A still-running promise from a timed-out or
cancelled decision is not restarted in the same document; the page can settle
it and the user can request the action again. Closing to tray still hides the
window without running a guard.

The existing synchronous `window.__draconiumBeforeClose` remains the fallback
if the async hook is absent, and hosting without the Rust opt-in keeps the
legacy behavior. Use the native close button or `Draconium.window.close()`,
and Draconium's built-in shortcuts/API for guarded reloads. Browser
`window.close()`, ordinary page navigation, OS shutdown, process termination
and crashes are not controlled by this hook. The hook does not replace
periodic or atomic persistence.

## Basic verification

With one parent and one child fixture, delay the hook briefly and request quit
twice. Confirm each page is asked once and the app exits only after both
approve. Then repeat with a rejection, a timeout, or a child navigating
during the save; quit should be cancelled. Check child-only close and guarded
reload independently, and repeat without opt-in to check legacy behavior.
