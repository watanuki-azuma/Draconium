/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

const BEFORE_CLOSE = "__draconiumBeforeCloseAsync";
const registrations = new WeakMap();

export class CompatError extends Error {
  constructor(operation, code, message, options) {
    super(message, options);
    this.name = "CompatError";
    this.operation = operation;
    this.code = code;
  }
}

function invalidReply(operation) {
  return new CompatError(operation, "INVALID_REPLY", `Unexpected Draconium reply: ${operation}`);
}

function bridgeFailure(operation, cause) {
  return new CompatError(operation, "BRIDGE_FAILURE", `Draconium call failed: ${operation}`, { cause });
}

function decodeReply(operation, reply, cancelable = false) {
  if (reply?.ok === true && Object.hasOwn(reply, "data")) {
    return { canceled: false, data: reply.data };
  }
  if (reply?.ok === false && typeof reply.error === "string") {
    if (cancelable && reply.error === "cancelled") return { canceled: true };
    throw new CompatError(operation, "HOST_ERROR", reply.error);
  }
  throw invalidReply(operation);
}

async function request(operation, call, { cancelable = false } = {}) {
  let reply;
  try {
    reply = await call();
  } catch (cause) {
    throw bridgeFailure(operation, cause);
  }
  return decodeReply(operation, reply, cancelable);
}

function getOptionalMethod(bridge, group, method) {
  const operation = group + "." + method;
  const namespace = bridge[group];
  if (typeof namespace?.[method] !== "function") {
    throw new CompatError(operation, "BRIDGE_UNAVAILABLE", `Draconium bridge method unavailable: ${operation}`);
  }
  return namespace[method].bind(namespace);
}

function callSync(operation, call) {
  try {
    return call();
  } catch (cause) {
    throw bridgeFailure(operation, cause);
  }
}

function requestSync(bridge, group, method, ...args) {
  const operation = group + "." + method;
  const nativeMethod = getOptionalMethod(bridge, group, method);
  const reply = callSync(operation, () => nativeMethod(...args));
  return decodeReply(operation, reply).data;
}

// The host invokes a single hook. Registrations use last-installed precedence, and
// removing an older registration never reactivates it when a newer one is removed.
function setCloseHook(target, callback) {
  if (typeof callback !== "function") throw new TypeError("Expected a before-close callback");
  const existing = registrations.get(target);
  let state = existing;
  if (!state || target[BEFORE_CLOSE] !== state.dispatch) {
    const callbacks = [];
    state = {
      callbacks,
      previous: Object.getOwnPropertyDescriptor(target, BEFORE_CLOSE),
      dispatch(reason) {
        const entry = callbacks.at(-1);
        return entry ? entry.callback(reason) : true;
      },
    };
    Object.defineProperty(target, BEFORE_CLOSE, {
      configurable: true,
      writable: true,
      value: state.dispatch,
    });
    registrations.set(target, state);
  }

  const entry = { callback };
  state.callbacks.push(entry);
  return () => {
    const index = state.callbacks.indexOf(entry);
    if (index === -1) return;
    state.callbacks.splice(index, 1);
    if (state.callbacks.length !== 0 || registrations.get(target) !== state) return;
    registrations.delete(target);
    if (target[BEFORE_CLOSE] !== state.dispatch) return;
    if (state.previous) Object.defineProperty(target, BEFORE_CLOSE, state.previous);
    else delete target[BEFORE_CLOSE];
  };
}

export function createCompat(bridge = globalThis.Draconium, target = globalThis) {
  if (!bridge) throw new CompatError("createCompat", "BRIDGE_UNAVAILABLE", "Draconium is unavailable");

  const ipcRenderer = Object.freeze({
    async invoke(channel, ...args) {
      const operation = "ipcRenderer.invoke";
      if (typeof channel !== "string" || !channel.trim() || channel.startsWith("dn-")) {
        throw new CompatError(operation, "INVALID_ARGUMENT", "Expected an application IPC channel");
      }
      let payload;
      try {
        payload = JSON.stringify(args);
      } catch (cause) {
        throw new CompatError(operation, "INVALID_ARGUMENT", "IPC arguments must be JSON", { cause });
      }
      const { data } = await request(operation, () => bridge.invokeAsync(channel, payload));
      if (typeof data !== "string") throw invalidReply(operation);
      try {
        return JSON.parse(data);
      } catch {
        throw invalidReply(operation);
      }
    },
  });

  const dialog = Object.freeze({
    async openTextFile({ extensions = ["txt"] } = {}) {
      const operation = "dialog.openTextFile";
      const result = await request(
        operation,
        () => bridge.dialog.openFileAsync({ extensions, multiple: false }),
        { cancelable: true },
      );
      if (result.canceled) return { canceled: true };
      const { data } = result;
      const file = Array.isArray(data) && data.length === 1 ? data[0] : null;
      if (typeof file?.token !== "string" || !file.token || typeof file.name !== "string") {
        throw invalidReply(operation);
      }
      const read = await request(operation, () => bridge.files.readTextAsync(file.token), { cancelable: true });
      if (read.canceled) return { canceled: true };
      if (typeof read.data !== "string") throw invalidReply(operation);
      return { canceled: false, name: file.name, text: read.data };
    },

    async saveTextFile({ name, text }) {
      const operation = "dialog.saveTextFile";
      if (typeof name !== "string" || !name || typeof text !== "string") {
        throw new CompatError(operation, "INVALID_ARGUMENT", "Expected a file name and text");
      }
      const result = await request(
        operation,
        () => bridge.dialog.saveTextFileAsync({ name, text }),
        { cancelable: true },
      );
      if (!result.canceled && typeof result.data !== "string") throw invalidReply(operation);
      return { canceled: result.canceled };
    },
  });

  const windows = Object.freeze({
    async openChild({ url, title, width, height }) {
      const operation = "windows.openChild";
      if (typeof url !== "string" || !url) {
        throw new CompatError(operation, "INVALID_ARGUMENT", "Expected a child window URL");
      }
      const { data } = await request(operation, () => bridge.window.openChildAsync({ url, title, width, height }));
      if (data !== "opened") throw invalidReply(operation);
    },
  });

  const lifecycle = Object.freeze({
    setBeforeClose(callback) {
      return setCloseHook(target, callback);
    },
  });

  const windowMessaging = Object.freeze({
    connect() {
      const id = requestSync(bridge, "windowMessaging", "connect");
      if (typeof id !== "string" || !id) throw invalidReply("windowMessaging.connect");
      return id;
    },
    peers() {
      const peers = requestSync(bridge, "windowMessaging", "peers");
      if (!Array.isArray(peers) || !peers.every(peer => (
        typeof peer?.id === "string" && peer.id && (peer.role === "primary" || peer.role === "child")
      ))) throw invalidReply("windowMessaging.peers");
      return peers.map(({ id, role }) => ({ id, role }));
    },
    send(peer, topic, data) {
      const ack = requestSync(bridge, "windowMessaging", "send", peer, topic, data);
      if (ack !== "queued") throw invalidReply("windowMessaging.send");
    },
    onMessage(listener) {
      const operation = "windowMessaging.onMessage";
      if (typeof listener !== "function") {
        throw new CompatError(operation, "INVALID_ARGUMENT", "Expected a window message listener");
      }
      const subscribe = getOptionalMethod(bridge, "windowMessaging", "onMessage");
      const dispose = callSync(operation, () => subscribe(({ from, topic, data }) => {
        listener({ from, topic, data });
      }));
      if (typeof dispose !== "function") throw invalidReply(operation);
      let active = true;
      return () => {
        if (!active) return;
        active = false;
        dispose();
      };
    },
  });

  const menu = Object.freeze({
    async popup(items, position) {
      const operation = "menu.popup";
      const popup = getOptionalMethod(bridge, "menu", "popup");
      const { data } = await request(operation, () => popup(items, position));
      if (data !== null && typeof data !== "string") throw invalidReply(operation);
      return data;
    },
  });

  return Object.freeze({ ipcRenderer, dialog, windows, lifecycle, windowMessaging, menu });
}
