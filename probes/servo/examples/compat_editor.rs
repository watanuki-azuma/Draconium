/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Standalone compatibility prototype for shipping a desktop text editor with Servo.

use std::error::Error;

use draconium_host::{
    Capabilities, EmbeddedAsset, HostConfig, HostHandler, Url, WindowConfig, asset_url,
    json::parse_string, run,
};

const ANALYZE: &str = "compat:analyze";
const WINDOW_TOPICS: [&str; 2] = ["compat:ready", "compat:summary"];
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_PAYLOAD_BYTES: usize = 6 * MAX_TEXT_BYTES + 16;

macro_rules! compat_asset {
    ($name:literal) => {
        EmbeddedAsset {
            path: concat!("compat/", $name),
            bytes: include_bytes!(concat!("../ui/compat/", $name)),
        }
    };
}

const ASSETS: &[EmbeddedAsset] = &[
    compat_asset!("index.html"),
    compat_asset!("child.html"),
    compat_asset!("app.mjs"),
    compat_asset!("child.mjs"),
    compat_asset!("sdk.mjs"),
    compat_asset!("style.css"),
];

struct CompatEditor;

fn json_whitespace(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

fn parse_text(payload: &str) -> Option<String> {
    let array = json_whitespace(payload);
    let inner = json_whitespace(array.strip_prefix('[')?.strip_suffix(']')?);
    let (text, trailing) = parse_string(inner)?;
    json_whitespace(trailing).is_empty().then_some(text)
}

impl HostHandler for CompatEditor {
    fn handle_request(&mut self, command: &str, payload: &str) -> Result<String, String> {
        if command != ANALYZE {
            return Err("Unknown compatibility editor command".to_owned());
        }
        if payload.len() > MAX_PAYLOAD_BYTES {
            return Err("Analysis payload too large".to_owned());
        }
        let text =
            parse_text(payload).ok_or_else(|| "Expected one JSON string argument".to_owned())?;
        if text.len() > MAX_TEXT_BYTES {
            return Err("Analysis text exceeds 64 KiB UTF-8".to_owned());
        }

        let characters = text.chars().count();
        let lines = 1 + text
            .as_bytes()
            .iter()
            .enumerate()
            .filter(|&(idx, byte)| {
                *byte == b'\n' || (*byte == b'\r' && text.as_bytes().get(idx + 1) != Some(&b'\n'))
            })
            .count();
        Ok(format!("{{\"characters\":{characters},\"lines\":{lines}}}"))
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let config = HostConfig::new(
        "Draconium Compatibility Editor",
        Url::parse(&asset_url("compat/index.html"))?,
    )
    .with_window(WindowConfig::standard(960, 720))
    .with_embedded_assets(ASSETS)
    .with_capabilities(
        Capabilities::restricted()
            .with_app_commands([ANALYZE])
            .with_file_dialogs(true)
            .with_child_windows(true)
            .with_window_message_topics(WINDOW_TOPICS)
            .with_native_menus(cfg!(target_os = "windows")),
    )
    .with_async_close(true);

    run(config, CompatEditor, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyze_counts_scalar_values_and_logical_lines() {
        let stats = |payload| CompatEditor.handle_request(ANALYZE, payload).unwrap();
        assert_eq!(stats(r#"[""]"#), r#"{"characters":0,"lines":1}"#);
        assert_eq!(
            stats(r#" ["\uD83D\uDE80\r\n猫\n"] "#),
            r#"{"characters":5,"lines":3}"#
        );
        assert_eq!(stats(r#"["a\rb"]"#), r#"{"characters":3,"lines":2}"#);
    }

    #[test]
    fn analyze_rejects_wrong_shape_command_and_oversized_input() {
        for payload in [
            r#""text""#,
            r#"[]"#,
            r#"[9]"#,
            r#"["text","extra"]"#,
            r#"["text",]"#,
            r#"["text"]null"#,
            r#"["\uD800"]"#,
        ] {
            assert!(CompatEditor.handle_request(ANALYZE, payload).is_err());
        }
        assert!(
            CompatEditor
                .handle_request("compat:unknown", r#"["text"]"#)
                .is_err()
        );
        let maximum = format!("[\"{}\"]", "a".repeat(MAX_TEXT_BYTES));
        let oversized = format!("[\"{}\"]", "猫".repeat(MAX_TEXT_BYTES / 3 + 1));
        assert!(CompatEditor.handle_request(ANALYZE, &maximum).is_ok());
        assert!(CompatEditor.handle_request(ANALYZE, &oversized).is_err());
    }
}
