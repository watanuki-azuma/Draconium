/* SPDX-License-Identifier: MPL-2.0 */
import { installElectronFileBridge } from "./adapter.mjs";

installElectronFileBridge();
await import("./renderer.js");
