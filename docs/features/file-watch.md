# Local directory watch API

Enable this opt-in host capability with
`Capabilities::restricted().with_directory_watch(true)` (or add it to your
existing policy). It is off even in `standard_desktop()` and is never passed
to child WebViews. The initial implementation uses native Win32 change
notifications; other operating systems return an unsupported error.

`Draconium.directoryWatch.pickAndStart()` opens the native folder picker. It
takes no input path, and returns the standard reply envelope with
`data: { id, path }` if successful. `id` is a string scoped to the current
WebView; `path` is the chosen folder so the application can display it or
refresh the correct view. Mapped network drives and UNC paths are not
supported. Cancelling the picker starts nothing. Up to eight watches can be
active in a WebView.

`Draconium.directoryWatch.poll(id)` is nonblocking and returns a boolean in
`data`: true means at least one change was observed since registration or
the last successful poll; refresh the affected view. Changes can coalesce.
Only direct children are watched, and no filenames, operation counts or
individual change types are sent. The application chooses a polling cadence
(e.g. 250–500 ms while visible); no host timers or worker queues are active.
On a watch error the application can offer to reselect the folder and issue a
full refresh. The API is an invalidation hint, not a filesystem journal.

`Draconium.directoryWatch.stop(id)` releases the OS handle and returns true
in `data`. Allowed navigation, WebView closure or crash also releases
watches. Clearing a WebView's watches does not recycle its old IDs.

```js
const reply = Draconium.directoryWatch.pickAndStart();
if (reply.ok) {
  const { id, path } = reply.data;
  const timer = setInterval(() => {
    const status = Draconium.directoryWatch.poll(id);
    if (!status.ok) clearInterval(timer);
    else if (status.data) refreshFolder(path);
  }, 350);
  // Also call this when the UI no longer needs updates.
  const dispose = () => {
    clearInterval(timer);
    Draconium.directoryWatch.stop(id);
  };
  addEventListener("pagehide", dispose, { once: true });
}
```
