# Directed window messaging

`Draconium.windowMessaging` sends small JSON values between the primary and child WebViews of the same running host. Disabled by default; opt in to the topics the pages may send and receive:

```rust
let capabilities = Capabilities::restricted()
    .with_child_windows(true)
    .with_window_message_topics(["inspect.item", "inspect.ready"]);
```

Both documents must register. Call `connect()` after the page is ready (retry after loading if the host reports `window_message_document_not_ready`). It returns `{ ok, data }`, where `data` is this document's opaque peer ID. Registration is idempotent for the current document. For example, the following runs in a child after the primary has connected:

```js
const messaging = Draconium.windowMessaging;
const removeListener = messaging.onMessage(({ from, topic, data }) => {
  console.log(from, topic, data);
});

const connection = messaging.connect();
if (connection.ok) {
  const peers = messaging.peers();
  const primary = peers.ok && peers.data.find(peer => peer.role === "primary");
  if (primary) messaging.send(primary.id, "inspect.ready", { ready: true });
}

// When the view no longer needs incoming updates:
// removeListener();
```

`peers()` reports explicitly registered peers in the opposite role; siblings are not routable. The main page can reply directly to the `from` ID in a message. `send(peerId, topic, data)` returns an acknowledgment that the message was accepted into the queue, not a delivery receipt. If the recipient is not registered, reconnects, navigates, crashes, or closes, rediscover its ID. On a new document, re-register and attach fresh listeners. There is no queuing for pages that have not connected.

The host bounds encoded JSON at 16 KiB and the shared pending queue at 32 messages. Topics are 1–64 ASCII letters, digits, periods, underscores, hyphens or colons, matched exactly against the Rust allowlist. The host validates launch origin and topic policy on both sides at delivery, and the destination preload checks that the message belongs to that document before parsing and handing it to listeners. No cross-process IPC, broadcast, handles, return values, or arbitrary code execution are provided. This is a trusted application-page bridge, not a sandbox for hosting untrusted content.
