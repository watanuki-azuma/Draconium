# App-defined native popup menu

Windows only. Opt in when configuring the host:

```rust
let capabilities = Capabilities::restricted().with_native_menus(true);
```

The permission is off by default, including in `standard_desktop()`. A
same-app child window inherits this menu permission if its parent opted in;
the menu does not grant any app command or other OS permission.

```js
const canvas = document.querySelector("#canvas");
canvas.addEventListener("contextmenu", async (event) => {
  event.preventDefault();
  const reply = await Draconium.menu.popup(
    [
      { id: "open", label: "Open" },
      { type: "separator" },
      { id: "pin", label: "Pin", checked: true },
      {
        label: "More",
        submenu: [{ id: "rename", label: "Rename", enabled: false }],
      },
    ],
    { x: Math.max(0, Math.round(event.clientX)), y: Math.max(0, Math.round(event.clientY)) },
  );
  if (reply.ok && reply.data === "open") openSelection();
});
```

The anchor is relative to the calling window's client area, in logical pixels
(the same as viewport CSS pixels at default page zoom). The host scales it to
the current window DPI and requires the scaled anchor to stay inside the client area
of a visible foreground window. A keyboard shortcut can use the bounding rectangle of
the focussed element as the anchor instead.

The promise resolves to `{ ok: true, data: string | null }` (selected item ID
or dismissal), or `{ ok: false, error: string }` for invalid input, a missing
permission, or an unsupported OS. Menu items have unique IDs of 1–64 ASCII
letters, digits, underscores, dots or hyphens. A menu has at most 64 entries
total, at most three submenu levels below the root, and plain-text labels
of at most 128 Unicode scalar values. No native callbacks or actions are
registered: the page decides what to do with the chosen ID.

Existing Servo context menus remain unchanged. The API does not create an
application menu bar or override the regular context menu automatically.
