/* SPDX-License-Identifier: MPL-2.0 */

//! Port of Electron's IPC Pattern 2, with a name-only renderer boundary.

use std::error::Error;

use draconium_host::{
    Capabilities, EmbeddedAsset, HostConfig, HostHandler, Url, WindowConfig, asset_url, run,
};

macro_rules! asset {
    ($name:literal) => {
        EmbeddedAsset {
            path: $name,
            bytes: include_bytes!(concat!("../ui/", $name)),
        }
    };
}

const ASSETS: &[EmbeddedAsset] = &[
    asset!("electron-ipc-pattern-2/index.html"),
    asset!("electron-ipc-pattern-2/bootstrap.mjs"),
    asset!("electron-ipc-pattern-2/adapter.mjs"),
    asset!("electron-ipc-pattern-2/renderer.js"),
];

struct FilePicker;

impl HostHandler for FilePicker {
    fn handle_request(&mut self, _command: &str, _payload: &str) -> Result<String, String> {
        Err("This example exposes no app command".to_owned())
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let config = HostConfig::new(
        "Electron IPC Pattern 2 Port",
        Url::parse(&asset_url("electron-ipc-pattern-2/index.html"))?,
    )
    .with_window(WindowConfig::standard(800, 600))
    .with_embedded_assets(ASSETS)
    .with_capabilities(Capabilities::restricted().with_file_dialogs(true));

    run(config, FilePicker, None)
}
