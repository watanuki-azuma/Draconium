/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use draconium_host::platform::{
    PlatformCapabilities, opacity_to_alpha, parse_hotkey, platform_capabilities,
    validate_custom_uri_scheme, validate_devtools_addr,
};
use draconium_host::{
    APP_AUTHORITY, AllowedAppCommands, AutomationContext, AutomationJsValue, CHIPS_SIZE,
    Capabilities, Capability, DEFAULT_CSP, DEFAULT_WINDOW_SIZE, DevOrigin, EmbeddedAsset,
    FLYOUT_SIZE, HostAutomation, HostConfig, HostHandler, LogicalPosition, LogicalSize,
    Presentation, SCHEME, SavedWindowState, Url, WindowConfig, asset_url, resolve_app_url,
    resolve_app_url_from, resolve_ui_path, resolve_ui_path_from, run, try_resolve_app_url_from,
};

struct DemoHandler {
    moved: Vec<LogicalPosition>,
}

impl HostHandler for DemoHandler {
    fn handle_request(&mut self, command: &str, payload: &str) -> Result<String, String> {
        Ok(format!("{command}:{payload}"))
    }

    fn on_window_moved(&mut self, position: LogicalPosition) {
        self.moved.push(position);
    }

    fn wants_background_polling(&self) -> bool {
        true
    }

    fn poll_background_event(&mut self) -> Option<(Cow<'static, str>, String)> {
        Some((Cow::Borrowed("tick"), "true".to_owned()))
    }
}

struct DemoAutomation;

impl HostAutomation for DemoAutomation {
    fn tick(&mut self, ctx: &mut AutomationContext<'_>) {
        if ctx.is_page_ready() && !ctx.is_closing() {
            ctx.request_exit();
        }
    }
}

#[test]
fn host_config_builders_accept_owned_and_borrowed_inputs() {
    let url = Url::parse(&asset_url("index.html")).expect("valid dn:// URL");
    let assets: &[EmbeddedAsset] = &[EmbeddedAsset {
        path: "index.html",
        bytes: b"<!doctype html><html></html>",
    }];
    let dev_origin =
        DevOrigin::parse("http://127.0.0.1:5173/workspace").expect("loopback dev origin");

    let window = WindowConfig::standard(900, 620)
        .with_tray(true)
        .with_transparent(true)
        .with_min_size(Some(LogicalSize::new(320, 240)))
        .with_max_size(Some(LogicalSize::new(1920, 1200)))
        .with_opacity(Some(0.9))
        .with_global_hotkey(Some((0, 0x78)));

    assert_eq!(window.initial_size, LogicalSize::new(900, 620));
    assert!(window.enable_tray);
    assert!(window.close_to_tray);
    assert!(window.transparent);
    assert_eq!(window.min_size, Some(LogicalSize::new(320, 240)));
    assert_eq!(window.max_size, Some(LogicalSize::new(1920, 1200)));
    assert_eq!(window.opacity, Some(0.9));
    assert_eq!(window.global_hotkey, Some((0, 0x78)));

    let custom_title = String::from("Runtime Title");
    let config = HostConfig::new("Initial Title", url)
        .with_title(custom_title)
        .with_window(window)
        .with_asset_root(None)
        .with_embedded_assets(assets)
        .with_screenshot(Some(PathBuf::from("out/capture.png")))
        .with_devtools(Some("127.0.0.1:7000".to_owned()))
        .with_single_instance("Draconium.ApiTest", true)
        .with_deep_link(Some("dn-test://open".to_owned()))
        .with_raw_args(vec!["--open".to_owned()])
        .with_autostart("Draconium.ApiTest", ["--background", "--minimized"])
        .with_crash_dir(PathBuf::from("crashes"))
        .with_capabilities(Capabilities::standard_desktop())
        .with_dev_origin(Some(dev_origin))
        .with_wasm_csp(true)
        .with_backdrop_filter(false)
        .with_native_tooltips(true)
        .with_reload_shortcuts(false)
        .with_async_close(true)
        .with_automation(DemoAutomation);

    assert_eq!(config.title, "Runtime Title");
    assert_eq!(
        config.single_instance_name.as_deref(),
        Some("Draconium.ApiTest")
    );
    assert_eq!(config.instance_tag, "Draconium.ApiTest");
    assert_eq!(config.autostart_app_name, "Draconium.ApiTest");
    assert_eq!(
        config.autostart_args,
        vec!["--background".to_owned(), "--minimized".to_owned()]
    );
    assert!(config.allow_wasm_csp);
    assert!(!config.backdrop_filter);
    assert!(config.native_tooltips);
    assert!(!config.allow_reload_shortcuts);
    assert!(config.allow_async_close);
    assert!(config.automation.is_some());

    let run_fn: fn(HostConfig, DemoHandler) -> Result<(), Box<dyn std::error::Error>> = run;
    let _ = run_fn;
}

#[test]
fn host_handler_and_automation_values_are_constructible() {
    let mut handler = DemoHandler { moved: Vec::new() };
    assert!(handler.wants_background_polling());
    assert_eq!(
        handler.poll_background_event(),
        Some((Cow::Borrowed("tick"), "true".to_owned()))
    );
    assert_eq!(handler.handle_request("echo", "ok").unwrap(), "echo:ok");
    assert_eq!(handler.on_presentation_changed(Presentation::Flyout), None);

    let bool_val = AutomationJsValue::Boolean(true);
    let num_val = AutomationJsValue::Number(42.5);
    let str_val = AutomationJsValue::String("done".to_owned());
    let other_val = AutomationJsValue::Other("Undefined".to_owned());
    assert_ne!(bool_val, num_val);
    assert_ne!(str_val, other_val);
}

#[test]
fn dev_origin_getters_and_validation() {
    let origin = DevOrigin::parse("http://localhost:5173/notes?id=1").expect("valid localhost");
    assert_eq!(origin.scheme(), "http");
    assert_eq!(origin.host(), "localhost");
    assert_eq!(origin.port(), 5173);
    assert_eq!(origin.initial_url(), "http://localhost:5173/notes?id=1");

    assert!(DevOrigin::parse("https://localhost:5173/").is_err());
    assert!(DevOrigin::parse("http://example.com:5173/").is_err());
}

#[test]
fn capabilities_builders_and_child_attenuation() {
    let caps = Capabilities::restricted()
        .with_app_command("single_cmd")
        .with_app_commands(["save_note", "load_note"])
        .with_external_links(true)
        .with_file_dialogs(true)
        .with_file_drop(true)
        .with_large_file_transfer(true)
        .with_child_file_drop(true)
        .with_directory_watch(true)
        .with_safe_storage(true)
        .with_notifications(true)
        .with_native_menus(true)
        .with_window_sizing(true)
        .with_opacity_control(true)
        .with_capture(true)
        .with_clipboard(true, true)
        .with_autostart(true)
        .with_protocol_client(true)
        .with_site_data(true)
        .with_child_windows(true)
        .with_window_message_topics(["doc:sync", "doc:ready"]);

    assert_eq!(
        caps.allowed_app_commands,
        AllowedAppCommands::AllowList(vec!["save_note".to_owned(), "load_note".to_owned()])
    );
    assert!(caps.check(Capability::LargeFileTransfer).is_ok());
    assert!(caps.check(Capability::DirectoryWatch).is_ok());
    assert!(caps.check(Capability::NativeMenus).is_ok());
    assert!(caps.check(Capability::WindowMessaging).is_ok());
    assert_eq!(Capability::WindowMessaging.as_str(), "window_messaging");

    let child = caps.attenuate_for_child();
    assert_eq!(child.allowed_app_commands, AllowedAppCommands::None);
    assert!(!child.allow_child_windows);
    assert!(!child.allow_file_dialogs);
    assert!(child.allow_file_drop);
    assert!(!child.allow_large_file_transfer);
    assert!(!child.allow_directory_watch);
    assert!(child.allow_native_menus);
    assert_eq!(child.window_message_topics, vec!["doc:ready", "doc:sync"]);
}

#[test]
fn protocol_url_window_state_and_platform_exports_work() {
    assert_eq!(SCHEME, "dn");
    assert_eq!(APP_AUTHORITY, "app");
    assert!(DEFAULT_CSP.contains("dn://app"));
    assert_eq!(asset_url("/docs/start.html"), "dn://app/docs/start.html");

    let base = Path::new(".");
    let _ = resolve_ui_path("ui/missing.html", "ui/missing.html");
    let _ = resolve_ui_path_from(base, "ui/missing.html", "ui/missing.html");
    let (dn_url, _) = try_resolve_app_url_from(
        base,
        true,
        None,
        "app.html",
        "ui/missing.html",
        "ui/missing.html",
    )
    .expect("dn asset resolution succeeds");
    assert_eq!(dn_url.as_str(), "dn://app/app.html");
    let (dn_url_2, _) = resolve_app_url_from(
        base,
        true,
        None,
        "app.html",
        "ui/missing.html",
        "ui/missing.html",
    );
    let (dn_url_3, _) =
        resolve_app_url(true, None, "app.html", "ui/missing.html", "ui/missing.html");
    assert_eq!(dn_url_2, dn_url);
    assert_eq!(dn_url_3, dn_url);

    let hud = WindowConfig::frameless_hud(CHIPS_SIZE, Some(LogicalPosition::new(12, 24)));
    assert_eq!(hud.initial_size, CHIPS_SIZE);
    assert_eq!(hud.initial_position, Some(LogicalPosition::new(12, 24)));
    assert!(hud.presentations);
    assert_ne!(DEFAULT_WINDOW_SIZE, FLYOUT_SIZE);

    let saved =
        SavedWindowState::from_config_json(r#"{"presentation":"chips","chips_x":10,"chips_y":20}"#);
    assert_eq!(saved.presentation, Some(Presentation::Chips));
    assert_eq!(
        saved.position_for(Presentation::Chips),
        Some(LogicalPosition::new(10, 20))
    );

    let platform_caps: PlatformCapabilities = platform_capabilities();
    assert!(!platform_caps.os.is_empty());
    assert_eq!(opacity_to_alpha(1.0), Some(255));
    assert!(parse_hotkey("Ctrl+Alt+Q").is_ok());
    assert!(validate_custom_uri_scheme("dn-app").is_ok());
    assert_eq!(
        validate_devtools_addr("localhost:7000").as_deref(),
        Ok("localhost:7000")
    );
}
