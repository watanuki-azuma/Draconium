# Native tooltip display

Windows apps can opt in with `HostConfig::with_native_tooltips(true)`.
The default is off. The setting also applies to child WebViews and is ignored
on other platforms and during non-interactive runs.

This displays the plain text of Servo's `EmbedderControl::Tooltip` near the
pointer in a native, non-activating Windows common control. The host does not
implement HTML hover semantics or add a JavaScript tooltip API: which elements
emit this event is determined by the pinned Servo version. This change is based
on the Servo 0.9 migration in Draconium #18. Keep accessible names and
keyboard-accessible descriptions in the application UI.

The host shows a tooltip only for a visible, focused owner whose pointer is
inside the client area. A matching Servo hide request dismisses it; pointer
exit, scrolling, clicking, window movement, resize, DPI or focus changes,
navigation and closing also clear it. Text is capped at 600 characters and
treated as literal text, not as markup or accelerator syntax. Very large
virtual desktops may exceed the signed 16-bit tracking coordinates of the
native control; out-of-range positions are ignored rather than wrapped.

## Manual Windows smoke check

1. Enable the flag in the app's host configuration. Serve a local page with a
   broken image such as `<img src="missing.png" alt="Tooltip &amp; test">`.
   Hover the element and check that the text appears without stealing focus.
2. Move away, scroll, switch focus and close the child window while the
   tooltip is open. Verify it disappears and clicks still reach the page.
3. Repeat on a secondary display with a different scale and verify placement.
   Confirm that disabling the flag suppresses the native display.
