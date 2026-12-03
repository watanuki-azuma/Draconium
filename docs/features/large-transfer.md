# Native large-file copy

Opt in on the Rust host with
`Capabilities::restricted().with_file_dialogs(true).with_large_file_transfer(true)`.
This does not grant the capability to child windows.

```js
const picked = await Draconium.dialog.openFileAsync();
if (picked.ok && picked.data.length === 1) {
  const { token } = picked.data[0];
  const copy = await Draconium.files.copyToAsync(token, { name: "backup.bin" });
  if (copy.ok) console.log("Saved:", copy.data);
}
```

A token from an enabled file drop is accepted as well. The optional name is
only a dialog suggestion. The native save dialog grants the destination;
JavaScript never supplies a destination path and receives only its basename
on success. A dismissed save dialog returns `cancelled`.

The host runs the native save dialog and copy in its bounded async worker
pool. The file bytes stay in native code; no whole-file allocation or
Base64 encoding is involved. The host opens and validates the source before the save dialog. The operation copies
ordinary files up to 64 GiB. It stages alongside the destination, then publishes a complete copy
via a hard link that cannot replace an existing path. A destination
filesystem without hard links returns an error rather than a weaker fallback.
Leaving the granting document cancels work at the next chunk or before publication.
A completed output remains saved. The API does not provide transfer progress,
manual cancellation after the save dialog, or a snapshot of simultaneous edits.
A forced process shutdown can leave an unpublished `.part` file requiring
cleanup; normal exits from the worker remove it.
