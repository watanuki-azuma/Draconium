export type JsonValue = null | boolean | number | string | JsonValue[] | { [key: string]: JsonValue };

export interface OpenTextOptions {
  extensions?: string[];
}
export interface SaveTextOptions {
  name: string;
  text: string;
}
export type OpenTextResult = { canceled: true } | { canceled: false; name: string; text: string };
export interface SaveTextResult {
  canceled: boolean;
}

export interface ChildWindowOptions {
  url: string;
  title?: string;
  width?: number;
  height?: number;
}
export type CloseReason = "close" | "quit" | "reload" | "hard-reload";
export type BeforeClose = (reason: CloseReason) => boolean | Promise<boolean>;

export interface WindowPeer {
  id: string;
  role: "primary" | "child";
}
export interface WindowMessage {
  from: string;
  topic: string;
  data: JsonValue;
}
export interface NativeMenuPosition {
  x: number;
  y: number;
}
export type NativeMenuItem =
  | { type: "separator" }
  | { id: string; label: string; enabled?: boolean; checked?: boolean }
  | { label: string; enabled?: boolean; submenu: readonly NativeMenuItem[] };

type Reply<T> = { ok: true; data: T } | { ok: false; error: string };

export interface DraconiumBridge {
  invokeAsync(channel: string, payload: string): Promise<Reply<string>>;
  dialog: {
    openFileAsync(options: { extensions: string[]; multiple: false }): Promise<Reply<{ token: string; name: string; size: number }[]>>;
    saveTextFileAsync(options: SaveTextOptions): Promise<Reply<string>>;
  };
  files: {
    readTextAsync(token: string): Promise<Reply<string>>;
  };
  window: {
    openChildAsync(options: ChildWindowOptions): Promise<Reply<string>>;
  };
  windowMessaging?: {
    connect(): Reply<string>;
    peers(): Reply<WindowPeer[]>;
    send(peer: string, topic: string, data: JsonValue): Reply<string>;
    onMessage(listener: (message: WindowMessage) => void): () => void;
  };
  menu?: {
    popup(items: readonly NativeMenuItem[], position: NativeMenuPosition): Promise<Reply<string | null>>;
  };
}

export type CompatErrorCode = "INVALID_ARGUMENT" | "INVALID_REPLY" | "HOST_ERROR" | "BRIDGE_FAILURE" | "BRIDGE_UNAVAILABLE";

export class CompatError extends Error {
  readonly operation: string;
  readonly code: CompatErrorCode;
  constructor(operation: string, code: CompatErrorCode, message: string, options?: ErrorOptions);
}

export interface Compat {
  readonly ipcRenderer: {
    invoke<T extends JsonValue = JsonValue>(channel: string, ...args: JsonValue[]): Promise<T>;
  };
  readonly dialog: {
    openTextFile(options?: OpenTextOptions): Promise<OpenTextResult>;
    saveTextFile(options: SaveTextOptions): Promise<SaveTextResult>;
  };
  readonly windows: {
    openChild(options: ChildWindowOptions): Promise<void>;
  };
  readonly lifecycle: {
    setBeforeClose(callback: BeforeClose): () => void;
  };
  readonly windowMessaging: {
    connect(): string;
    peers(): WindowPeer[];
    send(peer: string, topic: string, data: JsonValue): void;
    onMessage(listener: (message: WindowMessage) => void): () => void;
  };
  readonly menu: {
    popup(items: readonly NativeMenuItem[], position: NativeMenuPosition): Promise<string | null>;
  };
}

export function createCompat(bridge?: DraconiumBridge, target?: object): Compat;
