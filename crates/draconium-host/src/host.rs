/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// Reusable Servo desktop WebView host (public API stabilized in Milestone D).

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use euclid::Scale;
use servo::user_contents::UserStyleSheet;
use servo::{
    AllowOrDenyRequest, CompositionEvent, CompositionState, ConsoleLogLevel, ContextMenuAction,
    ContextMenuItem, CreateNewWebViewRequest, Cursor, DeviceIntPoint, DeviceIntRect, DeviceIntSize,
    DevicePoint, EmbedderControl, EmbedderControlId, EventLoopWaker, ImeEvent, InputEvent, JSValue,
    LoadStatus, MouseButtonAction, MouseButtonEvent, MouseLeftViewportEvent, MouseMoveEvent,
    NavigationRequest, Notification, PermissionRequest, Preferences, RenderingContext, RgbColor,
    ScreenGeometry, SelectElementOptionOrOptgroup, Servo, ServoBuilder, ServoDelegate, ServoError,
    SimpleDialog, SiteData, StorageType, Theme, UserContentManager, UserScript, WebView,
    WebViewBuilder, WebViewDelegate, WheelDelta, WheelEvent, WheelMode, WindowRenderingContext,
};
use url::Url;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey as WinitNamedKey, PhysicalKey};
#[cfg(target_os = "windows")]
use winit::platform::windows::WindowAttributesExtWindows;
#[cfg(target_os = "windows")]
use winit::raw_window_handle::RawWindowHandle;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{
    Fullscreen, ResizeDirection, UserAttentionType, Window, WindowId, WindowLevel,
};

use crate::bridge::{self, AsyncCallId, BridgeCommand, DevOrigin, WindowCommand};
use crate::embedder_ui::{self, PopupMenuEntry};
use crate::host_state::{
    self, AsyncByteBudget, AsyncWorkers, AttentionLevel, MAX_CHILD_WINDOWS, MAX_PENDING_CAPTURES,
    MAX_PENDING_IPC, MAX_PENDING_PAGE_EVENTS, MAX_SET_WINDOW_SIZE, MIN_SET_WINDOW_SIZE,
    MoveDebounce, ResizeEdge, close_poll_deadline, close_timed_out, parse_attention_level,
    parse_bridge_bool, parse_resize_edge, parse_size_request, queue_request,
};
use crate::input;
use crate::lifecycle::{self, Action as LifecycleAction, Lifecycle, Phase as LifecyclePhase};
use crate::platform_services::{
    self, FileAccessRegistry, MAX_CAPABILITY_FILE_BYTES, SingleInstanceLock,
};
use crate::tray::{TrayAction, TrayConfig, TrayHandle};
use crate::window_state;

#[path = "window_messaging.rs"]
mod window_messaging;

const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(15);
const BACKGROUND_POLL_INTERVAL: Duration = Duration::from_secs(1);
const BEFORE_CLOSE_SCRIPT: &str = "typeof window.__draconiumBeforeClose === 'function' ? window.__draconiumBeforeClose() === true : true";

/// Public re-exports forming the stable host API surface for hosted apps.
pub use crate::policy::Capabilities;
pub use crate::window_state::{
    LogicalPosition as HostLogicalPosition, LogicalSize as HostLogicalSize, Presentation,
};

/// Result returned by [`AutomationContext::start_eval`] without exposing engine-specific JS types.
#[derive(Clone, Debug, PartialEq)]
pub enum AutomationJsValue {
    Boolean(bool),
    Number(f64),
    String(String),
    Other(String),
}

fn js_value_to_automation(value: JSValue) -> AutomationJsValue {
    match value {
        JSValue::Boolean(b) => AutomationJsValue::Boolean(b),
        JSValue::Number(n) => AutomationJsValue::Number(n),
        JSValue::String(s) => AutomationJsValue::String(s),
        other => AutomationJsValue::Other(format!("{other:?}")),
    }
}

/// Host automation handle passed to [`HostAutomation::tick`] on each event-loop iteration.
pub struct AutomationContext<'a> {
    webview: &'a WebView,
    servo: &'a Servo,
    delegate: &'a Rc<Delegate>,
    mouse_position: &'a mut DevicePoint,
    eval_result: &'a Rc<RefCell<Option<Result<AutomationJsValue, String>>>>,
    eval_pending: &'a mut bool,
    wake_until: &'a mut Option<Instant>,
}

impl AutomationContext<'_> {
    /// Returns `true` once the primary page has finished loading and painted a frame.
    pub fn is_page_ready(&self) -> bool {
        self.webview.load_status() == LoadStatus::Complete
            && self.delegate.geometry.has_painted.get()
    }

    /// Returns `true` when the host window is ready to exit (`should_exit`).
    pub fn is_exiting(&self) -> bool {
        self.delegate.lifecycle.should_exit.get()
    }

    /// Returns `true` while an asynchronous before-close / lifecycle check is in flight.
    pub fn is_closing(&self) -> bool {
        self.delegate.lifecycle.close_in_progress.get()
    }

    /// Evaluates `script` inside the primary WebView and wakes the event loop when finished.
    pub fn start_eval(&mut self, script: &str) {
        *self.eval_pending = true;
        *self.eval_result.borrow_mut() = None;
        let slot = self.eval_result.clone();
        let waker = self.delegate.runtime.waker.clone();
        self.webview.evaluate_javascript(script, move |res| {
            let mapped = res
                .map(js_value_to_automation)
                .map_err(|err| format!("{err:?}"));
            *slot.borrow_mut() = Some(mapped);
            waker.wake();
        });
        self.servo.spin_event_loop();
    }

    /// Polls the completion of the latest [`Self::start_eval`] request, if available.
    pub fn take_eval(&mut self) -> Option<Result<AutomationJsValue, String>> {
        if !*self.eval_pending {
            return None;
        }
        let result = self.eval_result.borrow_mut().take()?;
        *self.eval_pending = false;
        Some(result)
    }

    /// Dispatches a synthetic pointer move and delta-line wheel event to the primary WebView.
    pub fn send_wheel_lines(&mut self, x: f64, y: f64) {
        let point = DevicePoint::new(300.0, 300.0);
        *self.mouse_position = point;
        self.webview
            .notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(point.into())));
        self.webview
            .notify_input_event(InputEvent::Wheel(WheelEvent::new(
                WheelDelta {
                    x,
                    y,
                    z: 0.0,
                    mode: WheelMode::DeltaLine,
                },
                point.into(),
                servo::Modifiers::empty(),
            )));
        self.servo.spin_event_loop();
    }

    /// Initiates the host close flow (including any configured before-close guard).
    pub fn request_close(&self) {
        request_close(self.webview, self.delegate);
        self.servo.spin_event_loop();
    }

    /// Requests the host event loop to exit cleanly.
    pub fn request_exit(&self) {
        self.delegate.lifecycle.should_exit.set(true);
        self.delegate.runtime.waker.wake();
    }

    /// Requests a wake-up on or before `deadline` while driving an automation state machine.
    pub fn wake_at(&mut self, deadline: Instant) {
        *self.wake_until = Some(match *self.wake_until {
            Some(existing) => existing.min(deadline),
            None => deadline,
        });
    }
}

/// Optional automation driver attached via [`HostConfig::with_automation`].
pub trait HostAutomation: 'static {
    /// Executes one automation step per event-loop turn (and once right before exit).
    fn tick(&mut self, ctx: &mut AutomationContext<'_>);
}

/// Configuration required by the Draconium WebView host to launch a local UI.
///
/// Construct with [`HostConfig::new`] (which sets minimal, locked-down defaults)
/// and customize via the fluent `with_*` builders before passing to [`run`].
pub struct HostConfig {
    pub title: String,
    pub url: Url,
    pub window: WindowConfig,
    /// Directory holding the bundled UI assets. When set, the host serves
    /// `dn://app/...` from this directory (falling back to embedded assets).
    pub asset_root: Option<PathBuf>,
    /// Caller-supplied compiled-in fallback assets (`include_bytes!`) served
    /// under `dn://app/` when on-disk assets are absent.
    pub embedded_assets: &'static [crate::protocol::EmbeddedAsset],
    /// Optional PNG output path for automated screenshot capture (Milestone C).
    pub screenshot_path: Option<PathBuf>,
    /// Optional loopback-validated `host:port` for Servo's Firefox DevTools RDP server.
    pub devtools_addr: Option<String>,
    /// Optional Win32 mutex name to enforce a single running instance (`--single-instance`).
    pub single_instance_name: Option<String>,
    /// Deterministic instance tag used to name the primary OS event window for `WM_COPYDATA`.
    pub instance_tag: String,
    /// Optional initial deep-link URI passed on the command line (`--deep-link <uri>`).
    pub initial_deep_link: Option<String>,
    /// Raw CLI arguments forwarded to the primary instance when `--single-instance` exits early.
    pub raw_args: Vec<String>,
    /// Registry value name under `HKCU\...\Run` for `Draconium.autostart`.
    pub autostart_app_name: String,
    /// Default CLI flags appended to the executable path when registering autostart / URI schemes.
    pub autostart_args: Vec<String>,
    /// Directory where structured `.crash.json` reports are written on WebView crash or Rust panic.
    pub crash_dir: PathBuf,
    /// Declarative per-app security capability policy (Stage 1).
    pub capabilities: Capabilities,
    /// Optional loopback dev-server origin allowed by `--dev-url`.
    pub dev_origin: Option<DevOrigin>,
    /// Whether `'wasm-unsafe-eval'` is appended to `script-src` in the `dn://` CSP header.
    pub allow_wasm_csp: bool,
    /// Enables Servo's CSS backdrop filters.
    pub backdrop_filter: bool,
    /// Shows Servo hover tooltips using a native tracking control on Windows.
    pub native_tooltips: bool,
    /// Enables built-in reload shortcuts (`F5`, `Ctrl+R`, `Ctrl+F5`, `Ctrl+Shift+R`).
    pub allow_reload_shortcuts: bool,
    /// Wait for an opted-in page to finish saving before a native close or reload.
    pub allow_async_close: bool,
    /// Optional headless automation / self-test driver attached by the caller.
    pub automation: Option<Box<dyn HostAutomation>>,
}

impl HostConfig {
    /// Creates a host configuration with conservative defaults: a standard
    /// 1000x720 window, minimal capabilities, and no privileged OS hooks.
    pub fn new(title: impl Into<String>, url: Url) -> Self {
        Self {
            title: title.into(),
            url,
            window: WindowConfig::default(),
            asset_root: None,
            embedded_assets: &[],
            screenshot_path: None,
            devtools_addr: None,
            single_instance_name: None,
            instance_tag: "Local\\Draconium".to_owned(),
            initial_deep_link: None,
            raw_args: Vec::new(),
            autostart_app_name: "Draconium".to_owned(),
            autostart_args: Vec::new(),
            crash_dir: platform_services::default_crash_dir(),
            capabilities: Capabilities::restricted(),
            dev_origin: None,
            allow_wasm_csp: false,
            backdrop_filter: true,
            native_tooltips: false,
            allow_reload_shortcuts: true,
            allow_async_close: false,
            automation: None,
        }
    }

    /// Sets the window title used at startup and as the fallback after title resets.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Opts in to native Windows tooltip display on the main and child windows.
    /// Other platforms and non-interactive runs ignore this setting.
    pub fn with_native_tooltips(mut self, enabled: bool) -> Self {
        self.native_tooltips = enabled;
        self
    }

    pub fn with_window(mut self, window: WindowConfig) -> Self {
        self.window = window;
        self
    }

    pub fn with_asset_root(mut self, asset_root: Option<PathBuf>) -> Self {
        self.asset_root = asset_root;
        self
    }

    pub fn with_embedded_assets(
        mut self,
        embedded_assets: &'static [crate::protocol::EmbeddedAsset],
    ) -> Self {
        self.embedded_assets = embedded_assets;
        self
    }

    pub fn with_screenshot(mut self, screenshot_path: Option<PathBuf>) -> Self {
        self.screenshot_path = screenshot_path;
        self
    }

    /// Configures the local Firefox DevTools RDP server listen address
    /// (`127.0.0.1:<port>`, `localhost:<port>`, or `[::1]:<port>`).
    /// Non-loopback addresses are rejected by [`run`]. Interactive sessions
    /// confirm incoming connections through the native UI.
    pub fn with_devtools(mut self, devtools_addr: Option<String>) -> Self {
        self.devtools_addr = devtools_addr;
        self
    }

    pub fn with_single_instance(
        mut self,
        instance_tag: impl Into<String>,
        enforce_lock: bool,
    ) -> Self {
        let tag = instance_tag.into();
        self.single_instance_name = if enforce_lock {
            Some(tag.clone())
        } else {
            None
        };
        self.instance_tag = tag;
        self
    }

    pub fn with_deep_link(mut self, initial_deep_link: Option<String>) -> Self {
        self.initial_deep_link = initial_deep_link;
        self
    }

    pub fn with_raw_args(mut self, raw_args: Vec<String>) -> Self {
        self.raw_args = raw_args;
        self
    }

    pub fn with_autostart<I, S>(mut self, app_name: impl Into<String>, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.autostart_app_name = app_name.into();
        self.autostart_args = args.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_crash_dir(mut self, crash_dir: PathBuf) -> Self {
        self.crash_dir = crash_dir;
        self
    }

    pub fn with_capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn with_dev_origin(mut self, dev_origin: Option<DevOrigin>) -> Self {
        self.dev_origin = dev_origin;
        self
    }

    pub fn with_wasm_csp(mut self, allow_wasm_csp: bool) -> Self {
        self.allow_wasm_csp = allow_wasm_csp;
        self
    }

    pub fn with_backdrop_filter(mut self, enabled: bool) -> Self {
        self.backdrop_filter = enabled;
        self
    }

    /// Enables promise-based page close/reload guards for this host and its child windows.
    pub fn with_async_close(mut self, enabled: bool) -> Self {
        self.allow_async_close = enabled;
        self
    }

    pub fn with_reload_shortcuts(mut self, enabled: bool) -> Self {
        self.allow_reload_shortcuts = enabled;
        self
    }

    /// Attaches a non-interactive automation / self-test driver to this host run.
    pub fn with_automation(mut self, automation: impl HostAutomation + 'static) -> Self {
        self.automation = Some(Box::new(automation));
        self
    }
}

/// Native window attributes for a hosted Draconium application.
///
/// The defaults create a decorated 1000x720 window. Use
/// [`WindowConfig::standard`], [`WindowConfig::custom_chrome`], or
/// [`WindowConfig::frameless_hud`] for common desktop window archetypes.
#[derive(Clone, Copy)]
pub struct WindowConfig {
    pub decorations: bool,
    pub always_on_top: bool,
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub skip_taskbar: bool,
    pub initial_size: window_state::LogicalSize,
    pub initial_position: Option<window_state::LogicalPosition>,
    pub min_size: Option<window_state::LogicalSize>,
    pub max_size: Option<window_state::LogicalSize>,
    pub start_hidden: bool,
    /// Whether the app uses compact/expanded HUD presentations, enabling the
    /// `dn-window:chips` / `dn-window:flyout` bridge commands.
    pub presentations: bool,
    /// Enable the native system tray icon (Windows) for resident restore/quit.
    pub enable_tray: bool,
    /// Hide the window instead of quitting on `CloseRequested` when the system
    /// tray is active.
    pub close_to_tray: bool,
    /// Request a transparent window surface (`with_transparent(true)` +
    /// `shell_background_color_rgba = [0, 0, 0, 0]`).
    pub transparent: bool,
    /// Optional initial layered window opacity (`0.1..=1.0`, Windows).
    pub opacity: Option<f64>,
    /// Optional global hotkey `(win32_modifiers, win32_vk)` to toggle visibility.
    pub global_hotkey: Option<(u32, u32)>,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            decorations: true,
            always_on_top: false,
            skip_taskbar: false,
            initial_size: window_state::DEFAULT_WINDOW_SIZE,
            initial_position: None,
            min_size: None,
            max_size: None,
            start_hidden: false,
            presentations: false,
            enable_tray: false,
            close_to_tray: false,
            transparent: false,
            opacity: None,
            global_hotkey: None,
        }
    }
}

impl WindowConfig {
    /// Decorated desktop window with an explicit logical size.
    pub fn standard(width: u32, height: u32) -> Self {
        Self {
            initial_size: HostLogicalSize::new(width, height),
            ..Self::default()
        }
    }

    /// Frameless transparent window for apps that draw their own titlebar,
    /// corner radius, and resize borders (e.g. `--workspace`).
    pub fn custom_chrome(width: u32, height: u32) -> Self {
        Self {
            decorations: false,
            transparent: true,
            initial_size: HostLogicalSize::new(width, height),
            ..Self::default()
        }
    }

    /// Frameless, always-on-top, taskbar-free resident HUD with compact/expanded
    /// presentation switching.
    pub fn frameless_hud(
        initial_size: HostLogicalSize,
        initial_position: Option<HostLogicalPosition>,
    ) -> Self {
        Self {
            decorations: false,
            always_on_top: true,
            skip_taskbar: true,
            initial_size,
            initial_position,
            presentations: true,
            ..Self::default()
        }
    }

    pub fn with_tray(mut self, enabled: bool) -> Self {
        self.enable_tray = enabled;
        self.close_to_tray = enabled;
        self
    }

    pub fn with_transparent(mut self, enabled: bool) -> Self {
        self.transparent = enabled;
        self
    }

    pub fn with_min_size(mut self, min_size: Option<window_state::LogicalSize>) -> Self {
        self.min_size = min_size;
        self
    }

    pub fn with_max_size(mut self, max_size: Option<window_state::LogicalSize>) -> Self {
        self.max_size = max_size;
        self
    }

    pub fn with_opacity(mut self, opacity: Option<f64>) -> Self {
        self.opacity = opacity;
        self
    }

    pub fn with_global_hotkey(mut self, global_hotkey: Option<(u32, u32)>) -> Self {
        self.global_hotkey = global_hotkey;
        self
    }
}

/// Application-specific command handler invoked from JavaScript via the host bridge.
pub trait HostHandler {
    fn handle_request(&mut self, command: &str, payload: &str) -> Result<String, String>;

    /// Called by the host with the window's latest logical position after a
    /// move burst settles, and once more with the final position before a
    /// presentation switch, reload, or close. Default: ignore.
    fn on_window_moved(&mut self, _position: window_state::LogicalPosition) {}

    /// Called by the host after it switches the window presentation.
    /// Returns the saved position to restore for the new presentation, if
    /// any. Default: no restore.
    fn on_presentation_changed(
        &mut self,
        _presentation: Presentation,
    ) -> Option<window_state::LogicalPosition> {
        None
    }

    /// Whether this handler wants periodic [`Self::poll_background_event`]
    /// ticks from the host event loop. Apps that return `false` keep the event
    /// loop completely idle when nothing is animating.
    fn wants_background_polling(&self) -> bool {
        false
    }

    /// Optional background poll hook returning `(event_name, json_payload)` to
    /// push into the page via `window.Draconium.on(event_name, ...)`.
    fn poll_background_event(&mut self) -> Option<(Cow<'static, str>, String)> {
        None
    }
}

/// Resolves a UI asset relative to the executable first (for packaged builds),
/// then the current working directory, falling back to `base_dir` (typically
/// `Path::new(env!("CARGO_MANIFEST_DIR"))` in the caller crate).
pub fn resolve_ui_path_from(
    base_dir: &Path,
    exe_relative: &str,
    manifest_relative: &str,
) -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let packaged = dir.join(exe_relative);
        if packaged.is_file() {
            return packaged;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join(manifest_relative);
        if candidate.is_file() {
            return candidate;
        }
    }
    base_dir.join(manifest_relative)
}

/// Resolves a UI asset relative to the executable or current working directory.
pub fn resolve_ui_path(exe_relative: &str, manifest_relative: &str) -> PathBuf {
    resolve_ui_path_from(Path::new("."), exe_relative, manifest_relative)
}

/// Fallible counterpart of [`resolve_app_url_from`] that validates `dev_url`
/// (requiring a loopback `http://` origin) instead of panicking on invalid input.
pub fn try_resolve_app_url_from(
    base_dir: &Path,
    dn_assets: bool,
    dev_url: Option<&str>,
    file_name: &'static str,
    exe_relative: &str,
    manifest_relative: &str,
) -> Result<(Url, Option<PathBuf>), String> {
    let resolved = resolve_ui_path_from(base_dir, exe_relative, manifest_relative);
    let valid_local = if let Ok(canon) = resolved.canonicalize() {
        let parent_canon = resolved
            .parent()
            .and_then(|parent| parent.canonicalize().ok());
        match parent_canon {
            Some(parent) if canon.starts_with(&parent) => Some((canon, parent)),
            _ => {
                if !dn_assets && dev_url.is_none() {
                    return Err(
                        "UI entry asset escapes its parent directory via symlink or junction"
                            .to_owned(),
                    );
                }
                None
            }
        }
    } else {
        None
    };
    let root = valid_local.as_ref().map(|(_, parent)| parent.clone());
    if let Some(raw_dev) = dev_url {
        let origin = DevOrigin::parse(raw_dev)?;
        let url = Url::parse(origin.initial_url())
            .map_err(|err| format!("--dev-url is not a valid URL: {err}"))?;
        return Ok((url, root));
    }
    if dn_assets || valid_local.is_none() {
        let url = Url::parse(&crate::protocol::asset_url(file_name))
            .map_err(|err| format!("invalid dn:// asset URL: {err}"))?;
        Ok((url, root))
    } else {
        let url = Url::from_file_path(&valid_local.unwrap().0)
            .map_err(|()| "Invalid UI file path".to_owned())?;
        Ok((url, root))
    }
}

/// Resolves an app's startup URL and optional `dn://app/` asset root directory
/// using the caller crate's `base_dir` (typically `Path::new(env!("CARGO_MANIFEST_DIR"))`):
/// - `dev_url` (`http://127.0.0.1:<port>/...`) when provided,
/// - `dn://app/<file_name>` when `dn_assets` is true or disk assets are absent
///   (single-binary embedded fallback),
/// - `file://` by default during local disk checkout runs.
///
/// # Panics
/// Panics when the supplied URL or the resolved asset path is invalid. Use
/// [`try_resolve_app_url_from`] to propagate validation and I/O errors.
pub fn resolve_app_url_from(
    base_dir: &Path,
    dn_assets: bool,
    dev_url: Option<&str>,
    file_name: &'static str,
    exe_relative: &str,
    manifest_relative: &str,
) -> (Url, Option<PathBuf>) {
    try_resolve_app_url_from(
        base_dir,
        dn_assets,
        dev_url,
        file_name,
        exe_relative,
        manifest_relative,
    )
    .expect("validated --dev-url or local UI asset resolves")
}

/// Resolves an app's startup URL and optional `dn://app/` asset root directory
/// relative to the executable or current working directory.
///
/// # Panics
/// Panics when [`resolve_app_url_from`] would panic for the current directory.
pub fn resolve_app_url(
    dn_assets: bool,
    dev_url: Option<&str>,
    file_name: &'static str,
    exe_relative: &str,
    manifest_relative: &str,
) -> (Url, Option<PathBuf>) {
    resolve_app_url_from(
        Path::new("."),
        dn_assets,
        dev_url,
        file_name,
        exe_relative,
        manifest_relative,
    )
}

/// Starts the single-window Servo host with the given UI configuration and request handler.
pub fn run(
    mut config: HostConfig,
    handler: impl HostHandler + 'static,
) -> Result<(), Box<dyn Error>> {
    let window_limits = effective_window_limits(&config)?;
    crate::protocol::validate_embedded_assets(config.embedded_assets)?;
    if let Some(raw_addr) = config.devtools_addr.take() {
        config.devtools_addr = Some(platform_services::validate_devtools_addr(&raw_addr)?);
    }
    // Another caller in the same process may already have installed a CryptoProvider.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let crash_dir_for_panic = config.crash_dir.clone();
    let app_title_for_panic = config.title.clone();
    let url_for_panic = config.url.to_string();
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !servo::should_panic_hook_suppress_termination() {
            let reason = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic payload".to_owned()
            };
            let location = info
                .location()
                .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
            let report = platform_services::CrashReport::new(
                &app_title_for_panic,
                &url_for_panic,
                "rust-panic",
                &reason,
                location,
            );
            // Already unwinding inside a panic hook; secondary crash-report I/O failures cannot be propagated.
            let _ = platform_services::write_crash_report(&crash_dir_for_panic, &report);
        }
        prev_hook(info);
    }));

    let event_loop = EventLoop::<HostEvent>::with_user_event().build()?;
    let screenshot_job = config.screenshot_path.clone().map(ScreenshotJob::new);
    let automation = config.automation.take();
    let mut app = App {
        waker: Waker(event_loop.create_proxy()),
        config: Some(config),
        handler: Some(Box::new(handler)),
        automation,
        automation_eval: Rc::new(RefCell::new(None)),
        automation_eval_pending: false,
        automation_wake_until: None,
        screenshot_job,
        state: None,
        window_limits,
        startup_error: None,
    };
    event_loop.run_app(&mut app)?;
    if let Some(error) = app.startup_error {
        return Err(error.into());
    }
    Ok(())
}

struct App {
    waker: Waker,
    config: Option<HostConfig>,
    handler: Option<Box<dyn HostHandler>>,
    automation: Option<Box<dyn HostAutomation>>,
    automation_eval: Rc<RefCell<Option<Result<AutomationJsValue, String>>>>,
    automation_eval_pending: bool,
    automation_wake_until: Option<Instant>,
    screenshot_job: Option<ScreenshotJob>,
    state: Option<State>,
    window_limits: (window_state::LogicalSize, window_state::LogicalSize),
    startup_error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CaptureFormat {
    Png,
    Pdf,
}

struct PendingCapture {
    format: CaptureFormat,
    suggested: String,
    call_id: Option<AsyncCallId>,
}

enum PendingSessionOp {
    ListSiteData {
        call_id: Option<AsyncCallId>,
    },
    ClearSiteData {
        call_id: Option<AsyncCallId>,
    },
    ClearCookies {
        session_only: bool,
        call_id: Option<AsyncCallId>,
    },
    ClearCache {
        call_id: Option<AsyncCallId>,
    },
}

enum PendingChildWindow {
    FromBridge {
        origin_window: WindowId,
        url: Url,
        title: String,
        width: u32,
        height: u32,
        call_id: Option<AsyncCallId>,
    },
    FromServoRequest(CreateNewWebViewRequest),
}

enum PendingAsyncTask {
    App {
        call_id: AsyncCallId,
        command: String,
        payload: String,
    },
    Window {
        call_id: AsyncCallId,
        command: WindowCommand,
        payload: String,
        parse_json: bool,
    },
}

struct PageEvent {
    name: Cow<'static, str>,
    json: String,
}

#[derive(Default)]
struct FileDropState {
    hovering: bool,
    paths: Vec<PathBuf>,
    position: Option<PhysicalPosition<i32>>,
    extra_files: usize,
    document: Option<lifecycle::DocumentLease>,
}

impl FileDropState {
    fn hover(&mut self, delegate: &Delegate, webview: &WebView) {
        if delegate.security.capabilities.allow_file_drop && !self.hovering {
            self.hovering = true;
            if webview.load_status() == LoadStatus::Complete {
                delegate.dispatch_page_event(webview, "file-drop-hover", "{}");
            }
        }
    }

    fn cancel(&mut self, delegate: &Delegate, webview: &WebView) {
        if std::mem::take(&mut self.hovering) && webview.load_status() == LoadStatus::Complete {
            delegate.dispatch_page_event(webview, "file-drop-cancel", "{}");
        }
    }

    fn drop_file(&mut self, delegate: &Delegate, path: PathBuf) {
        self.hovering = false;
        if !delegate.security.capabilities.allow_file_drop {
            return;
        }
        if self
            .document
            .as_ref()
            .is_some_and(|lease| !lease.is_current())
        {
            *self = Self::default();
        }
        if self.paths.is_empty() {
            self.position = current_drop_position(&delegate.runtime.window);
            self.document = Some(delegate.security.document.lease());
        }
        if self.paths.len() < platform_services::MAX_CAPABILITY_TOKENS {
            self.paths.push(path);
        } else {
            self.extra_files = self.extra_files.saturating_add(1);
        }
    }

    fn flush(&mut self, delegate: &Delegate, webview: &WebView) -> bool {
        if self
            .document
            .as_ref()
            .is_some_and(|lease| !lease.is_current())
        {
            *self = Self::default();
            return false;
        }
        if self.paths.is_empty() || webview.load_status() != LoadStatus::Complete {
            return false;
        }
        let dropped = std::mem::take(&mut self.paths);
        let extra_files = std::mem::take(&mut self.extra_files);
        let position = self.position.take();
        self.document = None;
        if !delegate.is_active_page_origin(webview) {
            return false;
        }
        let files = delegate
            .security
            .files
            .borrow_mut()
            .register_batch_json(&dropped);
        let coordinates = match position {
            Some(position) => {
                let scale = delegate.runtime.window.scale_factor().max(0.1)
                    * f64::from(webview.page_zoom());
                let x = (f64::from(position.x) / scale).round();
                let y = (f64::from(position.y) / scale).round();
                format!(r#""x":{x},"y":{y}"#)
            }
            None => r#""x":null,"y":null"#.to_owned(),
        };
        let json = format!("{{{coordinates},\"files\":{files},\"extraFiles\":{extra_files}}}");
        delegate.dispatch_page_event(webview, "file-drop", &json);
        true
    }
}

// Winit's DroppedFile event only supplies a path. Windows can query the
// pointer independently of the CursorMoved events suppressed during a drag.
fn current_drop_position(window: &Window) -> Option<PhysicalPosition<i32>> {
    #[cfg(target_os = "windows")]
    {
        let mut point = crate::win32_ffi::Point::default();
        let hwnd = hwnd_of(window);
        // SAFETY: point storage is live for both User32 calls; hwnd comes from winit.
        if hwnd != 0
            && unsafe {
                crate::win32_ffi::GetCursorPos(&mut point) != 0
                    && crate::win32_ffi::ScreenToClient(hwnd, &mut point) != 0
            }
        {
            return Some(PhysicalPosition::new(point.x, point.y));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        // Drop-coordinate cursor query is only available on Windows.
        let _ = window;
    }
    None
}

struct ChildWindowEntry {
    window_id: WindowId,
    // Drop `webview` before `_user_content_manager`, `rendering_context`, and `servo`.
    webview: WebView,
    _user_content_manager: Rc<UserContentManager>,
    rendering_context: Rc<WindowRenderingContext>,
    delegate: Rc<Delegate>,
    mouse_position: DevicePoint,
    modifiers: ModifiersState,
    composing: bool,
    file_drop: FileDropState,
}

struct State {
    // Drop all WebViews (primary and child) before `_user_content_manager`, rendering contexts, and Servo.
    webview: WebView,
    child_windows: Vec<ChildWindowEntry>,
    _user_content_manager: Rc<UserContentManager>,
    servo: Servo,
    rendering_context: Rc<WindowRenderingContext>,
    delegate: Rc<Delegate>,
    // Keep the single-instance lock alive for the lifetime of the window.
    _single_instance: Option<SingleInstanceLock>,
    // Keep the tray/OS-event window alive for the lifetime of the window.
    _tray: Option<Rc<TrayHandle>>,
    background_polling: bool,
    next_bg_poll: Instant,
    needs_spin: bool,
    mouse_position: DevicePoint,
    modifiers: ModifiersState,
    composing: bool,
    file_drop: FileDropState,
}

/// Core event-loop, window, and handler references for a hosted WebView.
struct HostRuntime {
    window: Rc<Window>,
    waker: Waker,
    handler: Rc<RefCell<Box<dyn HostHandler>>>,
    crash_dir: PathBuf,
    non_interactive: bool,
}

/// Origin confinement, capability ACL, and document-scoped resource handles.
struct SecurityContext {
    session_token: String,
    capabilities: Capabilities,
    dev_origin: Option<DevOrigin>,
    initial_url: Url,
    initial_file_dir: Option<PathBuf>,
    files: RefCell<FileAccessRegistry>,
    directory_watches: RefCell<crate::file_watch::DirectoryWatches>,
    document: lifecycle::DocumentLifetime,
}

/// Window bounds, title, visibility, paint/animation flags, and move persistence debounce.
struct WindowGeometryState {
    default_title: String,
    explicit_title: RefCell<Option<String>>,
    last_observed_fullscreen: Cell<bool>,
    consumed_f11: Cell<Option<PhysicalKey>>,
    last_inner_size: Cell<PhysicalSize<u32>>,
    min_size: window_state::LogicalSize,
    max_size: window_state::LogicalSize,
    window_visible: Cell<bool>,
    animating: Cell<bool>,
    has_painted: Cell<bool>,
    move_debounce: MoveDebounce,
}

/// OS-level integrations (autostart, system tray, presentations, dark mode).
struct PlatformIntegration {
    autostart_app_name: String,
    autostart_args: Vec<String>,
    tray: Option<Rc<TrayHandle>>,
    presentations: bool,
    tray_active: bool,
    close_to_tray: bool,
    dark_theme: Cell<bool>,
}

/// Native input, keyboard shortcuts, IME, and tracking tooltip state.
struct InputUiState {
    allow_reload_shortcuts: bool,
    primary_down: Cell<bool>,
    input_method: Cell<Option<EmbedderControlId>>,
    #[cfg(target_os = "windows")]
    tooltip: RefCell<Option<(EmbedderControlId, crate::native_tooltip::NativeTooltip)>>,
    #[cfg(target_os = "windows")]
    native_tooltips: bool,
}

/// Close, reload, exit, and asynchronous before-close lifecycle coordination.
struct LifecycleState {
    allow_async_close: bool,
    close_in_progress: Cell<bool>,
    close_started_at: Cell<Option<Instant>>,
    should_exit: Cell<bool>,
    exit_requested: Cell<bool>,
    reload_in_progress: Cell<bool>,
    reload_requested: Cell<bool>,
    hard_reload_requested: Cell<bool>,
    controller: Lifecycle,
}

/// Bounded queues and cross-window broker state for host/page IPC.
struct IpcBridgeState {
    pending_captures: RefCell<VecDeque<PendingCapture>>,
    capture_in_progress: Cell<bool>,
    pending_session_ops: RefCell<VecDeque<PendingSessionOp>>,
    pending_child_windows: RefCell<VecDeque<PendingChildWindow>>,
    pending_async_tasks: RefCell<VecDeque<PendingAsyncTask>>,
    pending_async_bytes: AsyncByteBudget,
    pending_page_events: RefCell<VecDeque<PageEvent>>,
    async_workers: AsyncWorkers,
    cached_site_data_json: RefCell<String>,
    window_messages: Rc<RefCell<window_messaging::Broker<WindowId>>>,
    window_message_lifetime: Rc<()>,
    window_message_primary: bool,
}

// The delegate does not own the WebView, avoiding any reference cycle.
struct Delegate {
    runtime: HostRuntime,
    security: SecurityContext,
    geometry: WindowGeometryState,
    platform: PlatformIntegration,
    input_ui: InputUiState,
    lifecycle: LifecycleState,
    ipc: IpcBridgeState,
}

fn effective_window_limits(
    config: &HostConfig,
) -> Result<(window_state::LogicalSize, window_state::LogicalSize), String> {
    let min_pair = config.window.min_size.map(|s| (s.width, s.height));
    let max_pair = config.window.max_size.map(|s| (s.width, s.height));
    let ((min_w, min_h), (max_w, max_h)) = host_state::compute_effective_window_limits(
        min_pair,
        max_pair,
        config.capabilities.allow_window_sizing,
    )?;
    Ok((
        window_state::LogicalSize::new(min_w, min_h),
        window_state::LogicalSize::new(max_w, max_h),
    ))
}

fn clears_tooltip(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::CursorLeft { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::Moved(_)
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. }
            | WindowEvent::Focused(false)
            | WindowEvent::CloseRequested
            | WindowEvent::Destroyed
    )
}

fn hwnd_of(window: &Window) -> isize {
    #[cfg(target_os = "windows")]
    {
        if let Ok(handle) = window.window_handle()
            && let RawWindowHandle::Win32(win32) = handle.as_raw()
        {
            return win32.hwnd.get();
        }
        0
    }
    #[cfg(not(target_os = "windows"))]
    {
        // Native HWND is only queried on Windows for Win32 dialogs, menus, and tooltips.
        let _ = window;
        0
    }
}

fn monitor_rects(window: &Window) -> Vec<(i32, i32, u32, u32)> {
    window
        .available_monitors()
        .map(|monitor| {
            let origin = monitor.position();
            let size = monitor.size();
            (origin.x, origin.y, size.width, size.height)
        })
        .collect()
}

fn physical_rect_visible(window: &Window, x: i32, y: i32, width: u32, height: u32) -> bool {
    let monitors = monitor_rects(window);
    window_state::window_rect_visible_on_any_monitor(x, y, width, height, &monitors)
}

fn logical_rect_visible(
    window: &Window,
    position: window_state::LogicalPosition,
    size: window_state::LogicalSize,
) -> bool {
    let scale = window.scale_factor();
    let physical_x = (f64::from(position.x) * scale).round() as i32;
    let physical_y = (f64::from(position.y) * scale).round() as i32;
    let physical_w = ((f64::from(size.width) * scale).round().max(1.0)) as u32;
    let physical_h = ((f64::from(size.height) * scale).round().max(1.0)) as u32;
    physical_rect_visible(window, physical_x, physical_y, physical_w, physical_h)
}

fn format_site_data_json(entries: &[SiteData]) -> String {
    let mut out = String::from("[");
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let name = entry.name();
        let types = entry.storage_types();
        let mut flags = Vec::new();
        if types.contains(StorageType::Cookies) {
            flags.push("\"cookies\"");
        }
        if types.contains(StorageType::Local) {
            flags.push("\"local\"");
        }
        if types.contains(StorageType::Session) {
            flags.push("\"session\"");
        }
        out.push_str(&format!(
            "{{\"name\":{},\"storage\":[{}]}}",
            crate::json::json_string(&name),
            flags.join(",")
        ));
    }
    out.push(']');
    out
}

impl Delegate {
    // The caller has made this window's rendering context current.
    fn paint_frame(&self, webview: &WebView, rendering_context: &WindowRenderingContext) {
        webview.paint();
        rendering_context.present();
        self.geometry.has_painted.set(true);
    }

    fn resize_viewport(
        &self,
        webview: &WebView,
        rendering_context: &WindowRenderingContext,
        servo: &Servo,
        size: PhysicalSize<u32>,
    ) -> bool {
        if size.width == 0
            || size.height == 0
            || self.geometry.last_inner_size.replace(size) == size
        {
            return false;
        }
        if let Err(err) = rendering_context.make_current() {
            eprintln!("[window] Failed to make rendering context current before resize: {err:?}");
        }
        webview.resize(size);
        self.sync_fullscreen(webview);
        servo.spin_event_loop();
        true
    }

    fn dispatch_page_event(&self, webview: &WebView, name: &str, json: &str) {
        if self.is_active_page_origin(webview)
            && let Some(script) =
                bridge::dispatch_script_for_origin(self.security.initial_url.as_str(), name, json)
        {
            webview.evaluate_javascript(script, |_| {});
        }
    }

    fn dispatch_when_loaded(
        &self,
        webview: &WebView,
        name: impl Into<Cow<'static, str>>,
        json: String,
    ) {
        let name = name.into();
        if webview.load_status() == LoadStatus::Complete {
            self.flush_page_events(webview);
            self.dispatch_page_event(webview, &name, &json);
        } else {
            let event_name = name.clone();
            if queue_request(
                &self.ipc.pending_page_events,
                MAX_PENDING_PAGE_EVENTS,
                PageEvent { name, json },
            )
            .is_err()
            {
                eprintln!("[host event] Dropped {event_name}: the page event queue is full");
            }
        }
    }

    fn flush_page_events(&self, webview: &WebView) -> bool {
        if webview.load_status() != LoadStatus::Complete {
            return false;
        }
        let events = std::mem::take(&mut *self.ipc.pending_page_events.borrow_mut());
        if events.is_empty() {
            return false;
        }
        for event in events {
            self.dispatch_page_event(webview, &event.name, &event.json);
        }
        true
    }

    fn queue_async(&self, task: PendingAsyncTask, bytes: usize) -> Result<String, String> {
        self.ipc.pending_async_bytes.try_reserve(bytes)?;
        if let Err(err) = queue_request(&self.ipc.pending_async_tasks, MAX_PENDING_IPC, task) {
            self.ipc.pending_async_bytes.release(bytes);
            return Err(err);
        }
        self.runtime.waker.wake();
        Ok("queued".to_owned())
    }

    fn revoke_document_access(&self) {
        self.security.document.revoke();
        self.security.files.borrow_mut().clear();
        self.security.directory_watches.borrow_mut().clear();
        self.ipc
            .window_messages
            .borrow_mut()
            .revoke(self.runtime.window.id());
        self.ipc.pending_async_tasks.borrow_mut().clear();
        self.ipc.pending_async_bytes.clear();
        self.ipc.pending_captures.borrow_mut().clear();
        self.ipc.pending_session_ops.borrow_mut().clear();
        self.ipc.pending_child_windows.borrow_mut().clear();
        self.dismiss_native_tooltip();
        if self.lifecycle.controller.current().is_some() {
            self.lifecycle.controller.deny();
            self.runtime.waker.wake();
        }
    }

    fn spawn_async(
        &self,
        call_id: AsyncCallId,
        job: impl FnOnce(&lifecycle::DocumentLease) -> Result<String, String> + Send + 'static,
    ) -> Result<String, String> {
        let slot = self.ipc.async_workers.try_reserve()?;
        let waker = self.runtime.waker.clone();
        let target_window = self.runtime.window.id();
        let document = self.security.document.lease();
        std::thread::Builder::new()
            .name("draconium-ipc".to_owned())
            .spawn(move || {
                if !document.is_current() {
                    return;
                }
                let result = job(&document);
                drop(slot);
                if !document.is_current() {
                    return;
                }
                let (ok, payload) = match result {
                    Ok(payload) => (true, payload),
                    Err(error) => (false, error),
                };
                send_async_reply(&waker, target_window, call_id, ok, payload, false);
            })
            .map_err(|err| format!("Failed to spawn background worker: {err}"))?;
        Ok("queued".to_owned())
    }

    fn sync_fullscreen(&self, webview: &WebView) {
        let observed = self.runtime.window.fullscreen().is_some();
        if self.geometry.last_observed_fullscreen.replace(observed) != observed {
            let data = if observed { "\"true\"" } else { "\"false\"" };
            webview
                .evaluate_javascript(bridge::dispatch_script("fullscreen-changed", data), |_| {});
        }
    }

    fn set_fullscreen(&self, webview: &WebView, enabled: bool) {
        self.runtime
            .window
            .set_fullscreen(enabled.then_some(Fullscreen::Borderless(None)));
        self.sync_fullscreen(webview);
    }

    fn handle_fullscreen_shortcut(
        &self,
        webview: &WebView,
        event: &KeyEvent,
        modifiers: ModifiersState,
        composing: bool,
        is_synthetic: bool,
    ) -> bool {
        let consumed = self.geometry.consumed_f11.get() == Some(event.physical_key);
        if event.repeat || is_synthetic {
            return consumed;
        }
        if event.state == ElementState::Released {
            if consumed {
                self.geometry.consumed_f11.set(None);
            }
            return consumed;
        }
        if !matches!(event.logical_key, WinitKey::Named(WinitNamedKey::F11)) {
            return false;
        }
        if composing
            || !modifiers.is_empty()
            || self.runtime.non_interactive
            || !self.security.capabilities.allow_window_sizing
        {
            self.geometry.consumed_f11.set(None);
            return false;
        }
        self.geometry.consumed_f11.set(Some(event.physical_key));
        self.set_fullscreen(webview, self.runtime.window.fullscreen().is_none());
        true
    }

    /// Deliver the pending window position to the app handler. With
    /// `force`, save immediately (presentation switch / reload / close);
    /// otherwise save only once the move burst has been quiet for a while.
    fn is_active_page_origin(&self, webview: &WebView) -> bool {
        let initial_url = self.security.initial_url.as_str();
        let trusted_launch_origin = bridge::has_supported_origin(initial_url)
            && (!bridge::is_file_url(initial_url) || self.security.initial_file_dir.is_some());
        trusted_launch_origin
            && webview.url().is_none_or(|current| {
                bridge::allows_navigation_for_origin_with_fs(
                    current.as_str(),
                    initial_url,
                    self.security.initial_file_dir.as_deref(),
                    self.security.dev_origin.as_ref(),
                )
            })
    }

    fn accepts_window_messages(&self, webview: &WebView) -> bool {
        webview.load_status() == LoadStatus::Complete
            && webview.url().is_some()
            && self.is_active_page_origin(webview)
            && !self.lifecycle.close_in_progress.get()
            && !self.lifecycle.should_exit.get()
            && !self.lifecycle.exit_requested.get()
            && !self.lifecycle.reload_requested.get()
            && !self.lifecycle.hard_reload_requested.get()
            && !self.lifecycle.reload_in_progress.get()
    }

    fn handle_window_message(
        &self,
        command: WindowCommand,
        payload: &str,
        webview: &WebView,
    ) -> Result<String, String> {
        if !self.accepts_window_messages(webview) {
            return Err("window_message_document_not_ready".to_owned());
        }
        let window = self.runtime.window.id();
        let mut broker = self.ipc.window_messages.borrow_mut();
        match command {
            WindowCommand::WindowMessageConnect => broker
                .register(
                    window,
                    self.ipc.window_message_primary,
                    &self.ipc.window_message_lifetime,
                    payload,
                    bridge::generate_session_token,
                )
                .map_err(str::to_owned),
            WindowCommand::WindowMessagePeers => {
                let from = broker
                    .source(window, payload)
                    .ok_or("window_message_not_connected")?;
                let peers = broker
                    .peers(from)
                    .map(|peer| {
                        let role = if peer.primary { "primary" } else { "child" };
                        format!(
                            r#"{{"id":{},"role":"{role}"}}"#,
                            crate::json::json_string(&peer.id)
                        )
                    })
                    .collect::<Vec<_>>();
                Ok(format!("[{}]", peers.join(",")))
            }
            WindowCommand::WindowMessageSend => {
                if payload.len() > window_messaging::MAX_MESSAGE_BYTES + 131 {
                    return Err("invalid_message_size".to_owned());
                }
                let mut parts = payload.splitn(4, '\n');
                let (Some(scope), Some(peer), Some(topic), Some(json)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                else {
                    return Err("invalid_window_message".to_owned());
                };
                if !window_messaging::valid_scope(peer)
                    || !self
                        .security
                        .capabilities
                        .permits_window_message_topic(topic)
                {
                    return Err("window_message_not_permitted".to_owned());
                }
                broker.queue(window, scope, peer, topic, json)?;
                self.runtime.waker.wake();
                Ok("queued".to_owned())
            }
            _ => Err("invalid_window_message_command".to_owned()),
        }
    }

    fn flush_pending_move(&self, force: bool) {
        if let Some((x, y)) = self
            .geometry
            .move_debounce
            .take_ready(force, Instant::now())
        {
            self.runtime
                .handler
                .borrow_mut()
                .on_window_moved(window_state::LogicalPosition::new(x, y));
        }
    }

    fn dismiss_native_tooltip(&self) {
        #[cfg(target_os = "windows")]
        self.input_ui.tooltip.borrow_mut().take();
    }

    fn set_window_visible(&self, visible: bool) {
        if !visible {
            self.dismiss_native_tooltip();
        }
        self.geometry.window_visible.set(visible);
        self.runtime.window.set_visible(visible);
        if visible {
            self.runtime.window.focus_window();
        }
    }

    fn deliver_notification(&self, title: &str, body: &str) {
        if !self.security.capabilities.allow_notifications {
            return;
        }
        if self.runtime.non_interactive {
            eprintln!("[notification] {title}: {body}");
            return;
        }
        let shown = self
            .platform
            .tray
            .as_ref()
            .is_some_and(|tray| tray.show_notification(title, body));
        if !shown {
            eprintln!("[notification] {title}: {body}");
        }
    }

    fn queue_capture(
        &self,
        format: CaptureFormat,
        payload: &str,
        call_id: Option<AsyncCallId>,
    ) -> Result<String, String> {
        let (default_name, ext) = match format {
            CaptureFormat::Png => ("capture.png", ".png"),
            CaptureFormat::Pdf => ("capture.pdf", ".pdf"),
        };
        let raw_name = crate::json::json_get_string(payload, "name")
            .unwrap_or_else(|| default_name.to_owned());
        let mut suggested = platform_services::sanitize_suggested_filename(&raw_name);
        if !suggested.to_ascii_lowercase().ends_with(ext) {
            suggested.push_str(ext);
        }
        if self.runtime.non_interactive {
            if let Some(cid) = call_id {
                // Event loop may already be shutting down during dry-run tests.
                let _ = self.runtime.waker.0.send_event(HostEvent::AsyncIpcReply {
                    target_window: self.runtime.window.id(),
                    call_id: cid,
                    ok: true,
                    payload: "dry-run".to_owned(),
                    is_json: false,
                });
            }
            return Ok("dry-run".to_owned());
        }
        queue_request(
            &self.ipc.pending_captures,
            MAX_PENDING_CAPTURES,
            PendingCapture {
                format,
                suggested,
                call_id,
            },
        )?;
        self.runtime.waker.wake();
        Ok("queued".to_owned())
    }

    /// Perform a host window/platform command sent through the authenticated
    /// preload bridge (`dn-tok:<nonce>:dn-window:*`).
    ///
    /// These commands are intercepted before the application handler: window
    /// and OS platform management is a host responsibility, identical for
    /// every app. Close, reload, capture, session ops, and child windows are
    /// queued here — the prompt is answered first, and `about_to_wait` runs
    /// the guarded/async flow.
    fn handle_window_command(
        &self,
        command: WindowCommand,
        payload: &str,
        call_id: Option<AsyncCallId>,
        webview: &WebView,
    ) -> Result<String, String> {
        self.security
            .capabilities
            .check_window_command_name(command.as_str())?;
        let hwnd = hwnd_of(&self.runtime.window);
        match command {
            WindowCommand::WindowMessageConnect
            | WindowCommand::WindowMessagePeers
            | WindowCommand::WindowMessageSend => {
                self.handle_window_message(command, payload, webview)
            }
            WindowCommand::Drag
            | WindowCommand::DragResize
            | WindowCommand::Minimize
            | WindowCommand::ToggleMaximize
            | WindowCommand::IsMaximized
            | WindowCommand::SetTitle
            | WindowCommand::SetFullscreen
            | WindowCommand::IsFullscreen
            | WindowCommand::SetAlwaysOnTop
            | WindowCommand::Focus
            | WindowCommand::RequestUserAttention
            | WindowCommand::GetBounds
            | WindowCommand::SetSize
            | WindowCommand::ShowChips
            | WindowCommand::ShowFlyout
            | WindowCommand::Hide
            | WindowCommand::Show
            | WindowCommand::Close
            | WindowCommand::Reload
            | WindowCommand::HardReload
            | WindowCommand::SetOpacity
            | WindowCommand::SetClickThrough => {
                self.handle_window_chrome_command(command, payload, hwnd, webview)
            }
            WindowCommand::GoBack
            | WindowCommand::GoForward
            | WindowCommand::CanGoBack
            | WindowCommand::CanGoForward
            | WindowCommand::ZoomIn
            | WindowCommand::ZoomOut
            | WindowCommand::ZoomReset
            | WindowCommand::OpenExternal => {
                self.handle_navigation_command(command, payload, webview)
            }
            WindowCommand::CapturePng | WindowCommand::ExportPdf | WindowCommand::ExportHtml => {
                self.handle_capture_export_command(command, payload, call_id, hwnd)
            }
            WindowCommand::SaveDownload
            | WindowCommand::DialogSaveFile
            | WindowCommand::ShowNativeMenu
            | WindowCommand::DialogOpenFile
            | WindowCommand::DialogSelectFolder
            | WindowCommand::FileReadText
            | WindowCommand::FileCopyTo
            | WindowCommand::FileReadBase64
            | WindowCommand::DirectoryWatchStart
            | WindowCommand::DirectoryWatchPoll
            | WindowCommand::DirectoryWatchStop => {
                self.handle_dialog_and_files_command(command, payload, hwnd)
            }
            WindowCommand::SafeStorageEncrypt
            | WindowCommand::SafeStorageDecrypt
            | WindowCommand::Notify
            | WindowCommand::GetTheme
            | WindowCommand::GetPlatform
            | WindowCommand::AutostartGet
            | WindowCommand::AutostartSet
            | WindowCommand::ProtocolClientSet
            | WindowCommand::ProtocolClientRemove => {
                self.handle_platform_bridge_command(command, payload)
            }
            WindowCommand::ClipboardReadText
            | WindowCommand::ClipboardWriteText
            | WindowCommand::ClipboardReadHtml
            | WindowCommand::ClipboardWriteHtml
            | WindowCommand::ClipboardReadImage
            | WindowCommand::ClipboardWriteImage
            | WindowCommand::ClipboardClear => {
                self.handle_clipboard_command(command, payload, hwnd)
            }
            WindowCommand::SessionListSiteData
            | WindowCommand::SessionClearSiteData
            | WindowCommand::SessionClearCookies
            | WindowCommand::SessionClearCache
            | WindowCommand::OpenChildWindow => {
                self.handle_session_and_child_command(command, payload, call_id)
            }
        }
    }

    fn handle_window_chrome_command(
        &self,
        command: WindowCommand,
        payload: &str,
        hwnd: isize,
        webview: &WebView,
    ) -> Result<String, String> {
        match command {
            WindowCommand::Drag => {
                // `drag_window` is only reliable while the primary button
                // press that asked for the drag is still held.
                if !self.input_ui.primary_down.get() {
                    return Err(
                        "dn-window:drag must be called while holding the primary mouse button"
                            .to_owned(),
                    );
                }
                self.runtime
                    .window
                    .drag_window()
                    .map_err(|err| format!("Failed to start window drag: {err:?}"))?;
                // On Windows the OS modal move loop consumes the matching
                // mouse-up, so clear the button state immediately once the
                // drag starts.
                self.input_ui.primary_down.set(false);
                Ok(String::new())
            }
            WindowCommand::DragResize => {
                if !self.input_ui.primary_down.get() {
                    return Err(
                        "dn-window:drag-resize must be called while holding the primary mouse button"
                            .to_owned(),
                    );
                }
                let dir = match parse_resize_edge(payload)? {
                    ResizeEdge::North => ResizeDirection::North,
                    ResizeEdge::South => ResizeDirection::South,
                    ResizeEdge::East => ResizeDirection::East,
                    ResizeEdge::West => ResizeDirection::West,
                    ResizeEdge::NorthEast => ResizeDirection::NorthEast,
                    ResizeEdge::NorthWest => ResizeDirection::NorthWest,
                    ResizeEdge::SouthEast => ResizeDirection::SouthEast,
                    ResizeEdge::SouthWest => ResizeDirection::SouthWest,
                };
                self.runtime
                    .window
                    .drag_resize_window(dir)
                    .map_err(|err| format!("Failed to start window resize: {err:?}"))?;
                self.input_ui.primary_down.set(false);
                Ok(String::new())
            }
            WindowCommand::Minimize => {
                self.runtime.window.set_minimized(true);
                Ok(String::new())
            }
            WindowCommand::ToggleMaximize => {
                let next = !self.runtime.window.is_maximized();
                self.runtime.window.set_maximized(next);
                Ok(if next { "true" } else { "false" }.to_owned())
            }
            WindowCommand::IsMaximized => Ok(if self.runtime.window.is_maximized() {
                "true"
            } else {
                "false"
            }
            .to_owned()),
            WindowCommand::SetTitle => {
                let title = if payload.trim().is_empty() {
                    self.geometry.explicit_title.replace(None);
                    self.geometry.default_title.clone()
                } else {
                    let title =
                        bridge::sanitize_window_title(payload, &self.geometry.default_title);
                    self.geometry.explicit_title.replace(Some(title.clone()));
                    title
                };
                self.runtime.window.set_title(&title);
                Ok(title)
            }
            WindowCommand::SetFullscreen => {
                let enabled = parse_bridge_bool(payload)?;
                if !self.runtime.non_interactive {
                    self.set_fullscreen(webview, enabled);
                }
                Ok(enabled.to_string())
            }
            WindowCommand::IsFullscreen => {
                Ok(self.runtime.window.fullscreen().is_some().to_string())
            }
            WindowCommand::SetAlwaysOnTop => {
                let enabled = parse_bridge_bool(payload)?;
                if self.runtime.non_interactive {
                    return Ok(enabled.to_string());
                }
                self.runtime.window.set_window_level(if enabled {
                    WindowLevel::AlwaysOnTop
                } else {
                    WindowLevel::Normal
                });
                Ok(enabled.to_string())
            }
            WindowCommand::Focus => {
                if !self.runtime.non_interactive {
                    self.runtime.window.focus_window();
                }
                Ok("ok".to_owned())
            }
            WindowCommand::RequestUserAttention => {
                let kind = match parse_attention_level(payload)? {
                    AttentionLevel::Critical => Some(UserAttentionType::Critical),
                    AttentionLevel::Informational => Some(UserAttentionType::Informational),
                    AttentionLevel::None => None,
                };
                if self.runtime.non_interactive {
                    return Ok("dry-run".to_owned());
                }
                self.runtime.window.request_user_attention(kind);
                Ok("ok".to_owned())
            }
            WindowCommand::GetBounds => {
                let scale = self.runtime.window.scale_factor();
                let (x, y) = self.runtime.window.outer_position().map_or_else(
                    |_| ("null".to_owned(), "null".to_owned()),
                    |position| {
                        let pos = position.to_logical::<i32>(scale);
                        (pos.x.to_string(), pos.y.to_string())
                    },
                );
                let size = self.runtime.window.inner_size().to_logical::<u32>(scale);
                let maximized = self.runtime.window.is_maximized();
                let fullscreen = self.runtime.window.fullscreen().is_some();
                Ok(format!(
                    "{{\"x\":{},\"y\":{},\"width\":{},\"height\":{},\"maximized\":{},\"fullscreen\":{},\"scaleFactor\":{:.4}}}",
                    x, y, size.width, size.height, maximized, fullscreen, scale,
                ))
            }
            WindowCommand::SetSize => {
                let min = (self.geometry.min_size.width, self.geometry.min_size.height);
                let max = (self.geometry.max_size.width, self.geometry.max_size.height);
                let (width, height) = parse_size_request(payload, min, max)?;
                if !self.runtime.non_interactive
                    && let Some(applied) = self
                        .runtime
                        .window
                        .request_inner_size(LogicalSize::new(width, height))
                {
                    self.geometry.last_inner_size.set(applied);
                    webview.resize(applied);
                    let actual = applied.to_logical::<u32>(self.runtime.window.scale_factor());
                    return Ok(format!("{}x{}", actual.width, actual.height));
                }
                Ok(format!("{width}x{height}"))
            }
            WindowCommand::ShowChips => {
                self.apply_presentation(webview, Presentation::Chips)?;
                Ok(String::new())
            }
            WindowCommand::ShowFlyout => {
                self.apply_presentation(webview, Presentation::Flyout)?;
                Ok(String::new())
            }
            WindowCommand::Hide => {
                if !self.platform.tray_active {
                    return Err(
                        "Cannot hide window when system tray is disabled (pass --tray)".to_owned(),
                    );
                }
                self.set_window_visible(false);
                Ok(String::new())
            }
            WindowCommand::Show => {
                self.set_window_visible(true);
                Ok(String::new())
            }
            WindowCommand::Close => {
                self.lifecycle.exit_requested.set(true);
                self.runtime.waker.wake();
                Ok(String::new())
            }
            WindowCommand::Reload => {
                self.lifecycle.reload_requested.set(true);
                self.runtime.waker.wake();
                Ok(String::new())
            }
            WindowCommand::HardReload => {
                self.lifecycle.hard_reload_requested.set(true);
                self.runtime.waker.wake();
                Ok(String::new())
            }
            WindowCommand::SetOpacity => {
                let value: f64 = payload
                    .trim()
                    .parse()
                    .map_err(|_| format!("Invalid opacity value: {payload}"))?;
                if self.runtime.non_interactive {
                    let alpha = platform_services::opacity_to_alpha(value)
                        .ok_or_else(|| "Invalid opacity value".to_owned())?;
                    return Ok(format!("{:.2}", f64::from(alpha) / 255.0));
                }
                platform_services::set_window_opacity(hwnd, value)?;
                Ok(String::new())
            }
            WindowCommand::SetClickThrough => {
                let enabled = parse_bridge_bool(payload)?;
                if self.runtime.non_interactive {
                    return Ok(enabled.to_string());
                }
                platform_services::set_window_click_through(hwnd, enabled)?;
                Ok(String::new())
            }
            _ => unreachable!("routed non-chrome command to chrome handler"),
        }
    }

    fn handle_navigation_command(
        &self,
        command: WindowCommand,
        payload: &str,
        webview: &WebView,
    ) -> Result<String, String> {
        match command {
            WindowCommand::GoBack => {
                if webview.can_go_back() {
                    // Returns Servo TraversalId; history navigation applies asynchronously.
                    let _ = webview.go_back(1);
                    return Ok("true".to_owned());
                }
                Ok("false".to_owned())
            }
            WindowCommand::GoForward => {
                if webview.can_go_forward() {
                    // Returns Servo TraversalId; history navigation applies asynchronously.
                    let _ = webview.go_forward(1);
                    return Ok("true".to_owned());
                }
                Ok("false".to_owned())
            }
            WindowCommand::CanGoBack => Ok(if webview.can_go_back() {
                "true"
            } else {
                "false"
            }
            .to_owned()),
            WindowCommand::CanGoForward => Ok(if webview.can_go_forward() {
                "true"
            } else {
                "false"
            }
            .to_owned()),
            WindowCommand::ZoomIn => {
                let next = window_state::step_zoom(webview.page_zoom(), 1);
                webview.set_page_zoom(next);
                Ok(format!("{next:.1}"))
            }
            WindowCommand::ZoomOut => {
                let next = window_state::step_zoom(webview.page_zoom(), -1);
                webview.set_page_zoom(next);
                Ok(format!("{next:.1}"))
            }
            WindowCommand::ZoomReset => {
                webview.set_page_zoom(1.0);
                Ok("1.0".to_owned())
            }
            WindowCommand::OpenExternal => {
                if !bridge::allows_external_url(payload) {
                    return Err(format!("Blocked external URL: {payload}"));
                }
                if self.runtime.non_interactive {
                    return Ok("dry-run".to_owned());
                }
                embedder_ui::open_external_url(payload)?;
                Ok(String::new())
            }
            _ => unreachable!("routed non-navigation command to navigation handler"),
        }
    }

    fn handle_capture_export_command(
        &self,
        command: WindowCommand,
        payload: &str,
        call_id: Option<AsyncCallId>,
        hwnd: isize,
    ) -> Result<String, String> {
        match command {
            WindowCommand::CapturePng => self.queue_capture(CaptureFormat::Png, payload, call_id),
            WindowCommand::ExportPdf => self.queue_capture(CaptureFormat::Pdf, payload, call_id),
            WindowCommand::ExportHtml => {
                let raw_name = crate::json::json_get_string(payload, "name")
                    .unwrap_or_else(|| "export.html".to_owned());
                let mut suggested = platform_services::sanitize_suggested_filename(&raw_name);
                let lower = suggested.to_ascii_lowercase();
                if !lower.ends_with(".html") && !lower.ends_with(".htm") {
                    suggested.push_str(".html");
                }
                let text = crate::json::json_get_string(payload, "text")
                    .ok_or_else(|| "Missing HTML (text) to export".to_owned())?;
                if text.len() > MAX_CAPABILITY_FILE_BYTES {
                    return Err("HTML payload exceeds size limit".to_owned());
                }
                if self.runtime.non_interactive {
                    return Ok("dry-run".to_owned());
                }
                let Some(dest) = embedder_ui::show_save_file_dialog(
                    hwnd,
                    &suggested,
                    &["html".to_owned()],
                    self.runtime.non_interactive,
                ) else {
                    return Err("cancelled".to_owned());
                };
                std::fs::write(&dest, text.as_bytes())
                    .map_err(|err| format!("Failed to save HTML: {err}"))?;
                let saved_name = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(suggested);
                Ok(saved_name)
            }
            _ => unreachable!("routed non-capture command to capture/export handler"),
        }
    }

    fn handle_dialog_and_files_command(
        &self,
        command: WindowCommand,
        payload: &str,
        hwnd: isize,
    ) -> Result<String, String> {
        match command {
            WindowCommand::SaveDownload | WindowCommand::DialogSaveFile => {
                let raw_name = crate::json::json_get_string(payload, "name")
                    .unwrap_or_else(|| "download.bin".to_owned());
                let suggested = platform_services::sanitize_suggested_filename(&raw_name);
                let mut extensions =
                    crate::json::json_get_string_array(payload, "extensions").unwrap_or_default();
                if extensions.is_empty()
                    && let Some((_, ext)) = suggested.rsplit_once('.')
                    && !ext.is_empty()
                {
                    extensions.push(ext.to_owned());
                }
                let bytes = if let Some(b64) = crate::json::json_get_string(payload, "dataBase64") {
                    platform_services::base64_decode(&b64, MAX_CAPABILITY_FILE_BYTES)?
                } else if let Some(text) = crate::json::json_get_string(payload, "text") {
                    if text.len() > MAX_CAPABILITY_FILE_BYTES {
                        return Err("Save payload exceeds size limit".to_owned());
                    }
                    text.into_bytes()
                } else {
                    return Err("Missing payload (text or dataBase64)".to_owned());
                };
                if self.runtime.non_interactive {
                    return Ok("dry-run".to_owned());
                }
                let Some(dest) = embedder_ui::show_save_file_dialog(
                    hwnd,
                    &suggested,
                    &extensions,
                    self.runtime.non_interactive,
                ) else {
                    return Err("cancelled".to_owned());
                };
                std::fs::write(&dest, &bytes)
                    .map_err(|err| format!("Failed to save file: {err}"))?;
                let saved_name = dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(suggested);
                Ok(saved_name)
            }
            WindowCommand::ShowNativeMenu => {
                let menu = crate::native_menu::Request::parse(payload)?;
                let scale = self.runtime.window.scale_factor();
                let size = self.runtime.window.inner_size();
                let (x, y) = menu
                    .client_anchor(scale, (size.width, size.height))
                    .ok_or_else(|| "native menu anchor is outside the client area".to_owned())?;
                let selected = embedder_ui::show_app_popup_menu(
                    hwnd,
                    x,
                    y,
                    &menu.entries,
                    self.runtime.non_interactive,
                )?;
                Ok(selected
                    .as_deref()
                    .map(crate::json::json_string)
                    .unwrap_or_else(|| "null".to_owned()))
            }
            WindowCommand::DialogOpenFile => {
                let extensions =
                    crate::json::json_get_string_array(payload, "extensions").unwrap_or_default();
                let multiple = crate::json::json_get_bool(payload, "multiple").unwrap_or(false);
                let document = self.security.document.lease();
                let Some(paths) = embedder_ui::show_open_file_dialog(
                    hwnd,
                    &extensions,
                    multiple,
                    self.runtime.non_interactive,
                )?
                else {
                    return Err("cancelled".to_owned());
                };
                if paths.len() > platform_services::MAX_CAPABILITY_TOKENS {
                    return Err(format!(
                        "Select at most {} files at once.",
                        platform_services::MAX_CAPABILITY_TOKENS
                    ));
                }
                if !document.is_current() {
                    return Err("cancelled".to_owned());
                }
                Ok(self.security.files.borrow_mut().register_batch_json(&paths))
            }
            WindowCommand::DialogSelectFolder => {
                let title = if payload.trim().is_empty() {
                    "Select destination folder"
                } else {
                    payload.trim()
                };
                let Some(folder) = embedder_ui::show_select_folder_dialog(
                    hwnd,
                    title,
                    self.runtime.non_interactive,
                ) else {
                    return Err("cancelled".to_owned());
                };
                Ok(folder.to_string_lossy().into_owned())
            }
            WindowCommand::FileReadText => self.security.files.borrow().read_text(payload),
            WindowCommand::FileCopyTo => Err("Use files.copyToAsync for native copies.".to_owned()),
            WindowCommand::FileReadBase64 => self.security.files.borrow().read_base64(payload),
            WindowCommand::DirectoryWatchStart => {
                self.security.directory_watches.borrow().check_start()?;
                if !payload.is_empty() {
                    return Err("directory watch paths must come from the picker".to_owned());
                }
                let document = self.security.document.lease();
                let folder = embedder_ui::show_select_folder_dialog(
                    hwnd,
                    "Select local folder to watch",
                    self.runtime.non_interactive,
                )
                .ok_or_else(|| "cancelled".to_owned())?;
                let path = crate::json::json_string(&folder.to_string_lossy());
                let mut watches = self.security.directory_watches.borrow_mut();
                if !document.is_current() {
                    return Err("directory watch request expired".to_owned());
                }
                let id = watches.start(folder)?;
                Ok(format!(r#"{{"id":"{id}","path":{path}}}"#))
            }
            WindowCommand::DirectoryWatchPoll => {
                self.security.directory_watches.borrow_mut().poll(payload)
            }
            WindowCommand::DirectoryWatchStop => {
                self.security.directory_watches.borrow_mut().stop(payload)
            }
            _ => unreachable!("routed non-file command to file/dialog handler"),
        }
    }

    fn handle_platform_bridge_command(
        &self,
        command: WindowCommand,
        payload: &str,
    ) -> Result<String, String> {
        match command {
            WindowCommand::SafeStorageEncrypt => {
                if payload.len() > MAX_CAPABILITY_FILE_BYTES {
                    return Err("Encrypted payload is too large".to_owned());
                }
                let encrypted = platform_services::dpapi_encrypt(payload.as_bytes())?;
                Ok(platform_services::base64_encode(&encrypted))
            }
            WindowCommand::SafeStorageDecrypt => {
                let ciphertext =
                    platform_services::base64_decode(payload, MAX_CAPABILITY_FILE_BYTES)?;
                let plain = platform_services::dpapi_decrypt(&ciphertext)?;
                String::from_utf8(plain)
                    .map_err(|_| "Decrypted payload is not valid UTF-8".to_owned())
            }
            WindowCommand::Notify => {
                let title = crate::json::json_get_string(payload, "title")
                    .unwrap_or_else(|| self.geometry.default_title.clone());
                let body = crate::json::json_get_string(payload, "body").unwrap_or_default();
                self.deliver_notification(&title, &body);
                Ok(String::new())
            }
            WindowCommand::GetTheme => Ok(if self.platform.dark_theme.get() {
                "dark".to_owned()
            } else {
                "light".to_owned()
            }),
            WindowCommand::GetPlatform => Ok(crate::platform::platform_capabilities().to_json()),
            WindowCommand::AutostartGet => {
                if self.runtime.non_interactive {
                    return Ok("false".to_owned());
                }
                let enabled =
                    platform_services::autostart_is_enabled(&self.platform.autostart_app_name)?;
                Ok(if enabled {
                    "true".to_owned()
                } else {
                    "false".to_owned()
                })
            }
            WindowCommand::AutostartSet => {
                let enabled = parse_bridge_bool(payload)?;
                if self.runtime.non_interactive {
                    return Ok(enabled.to_string());
                }
                let exe = std::env::current_exe()
                    .map_err(|err| format!("Failed to locate executable path: {err}"))?;
                let arg_refs: Vec<&str> = self
                    .platform
                    .autostart_args
                    .iter()
                    .map(String::as_str)
                    .collect();
                platform_services::autostart_set_enabled_for_exe(
                    &self.platform.autostart_app_name,
                    enabled,
                    &exe,
                    &arg_refs,
                )?;
                Ok(enabled.to_string())
            }
            WindowCommand::ProtocolClientSet => {
                let scheme = platform_services::validate_custom_uri_scheme(payload)?;
                if self.runtime.non_interactive {
                    return Ok(scheme);
                }
                let exe = std::env::current_exe()
                    .map_err(|err| format!("Failed to locate executable path: {err}"))?;
                let arg_refs: Vec<&str> = self
                    .platform
                    .autostart_args
                    .iter()
                    .map(String::as_str)
                    .collect();
                platform_services::register_uri_scheme_for_exe(
                    &scheme,
                    &self.platform.autostart_app_name,
                    &exe,
                    &arg_refs,
                )?;
                Ok(scheme)
            }
            WindowCommand::ProtocolClientRemove => {
                let scheme = platform_services::validate_custom_uri_scheme(payload)?;
                if self.runtime.non_interactive {
                    return Ok(scheme);
                }
                platform_services::unregister_uri_scheme(&scheme)?;
                Ok(scheme)
            }
            _ => unreachable!("routed non-platform command to platform handler"),
        }
    }

    fn handle_clipboard_command(
        &self,
        command: WindowCommand,
        payload: &str,
        hwnd: isize,
    ) -> Result<String, String> {
        match command {
            WindowCommand::ClipboardReadText => {
                if self.runtime.non_interactive {
                    return Ok(String::new());
                }
                platform_services::clipboard_read_text(hwnd)
            }
            WindowCommand::ClipboardWriteText => {
                if payload.len() > platform_services::MAX_CLIPBOARD_BYTES {
                    return Err("Clipboard text is too large".to_owned());
                }
                if self.runtime.non_interactive {
                    return Ok("dry-run".to_owned());
                }
                platform_services::clipboard_write_text(hwnd, payload)?;
                Ok(String::new())
            }
            WindowCommand::ClipboardReadHtml => {
                if self.runtime.non_interactive {
                    return Ok(String::new());
                }
                platform_services::clipboard_read_html(hwnd)
            }
            WindowCommand::ClipboardWriteHtml => {
                if payload.len() > platform_services::MAX_CLIPBOARD_BYTES {
                    return Err("Clipboard HTML is too large".to_owned());
                }
                if self.runtime.non_interactive {
                    return Ok("dry-run".to_owned());
                }
                platform_services::clipboard_write_html(hwnd, payload)?;
                Ok(String::new())
            }
            WindowCommand::ClipboardReadImage => {
                if self.runtime.non_interactive {
                    return Ok(
                        "{\"width\":0,\"height\":0,\"pngBase64\":\"\",\"dataUrl\":\"\"}".to_owned(),
                    );
                }
                platform_services::clipboard_read_image_json(hwnd)
            }
            WindowCommand::ClipboardWriteImage => {
                if let Some(bmp_b64) = crate::json::json_get_string(payload, "bmpBase64")
                    && !bmp_b64.is_empty()
                {
                    let bmp = platform_services::base64_decode(
                        &bmp_b64,
                        platform_services::MAX_CLIPBOARD_BYTES,
                    )?;
                    let dib = platform_services::decode_bmp_to_dib(&bmp)?;
                    if self.runtime.non_interactive {
                        return Ok("dry-run".to_owned());
                    }
                    platform_services::clipboard_write_image_dib(hwnd, &dib)?;
                } else if let Some(rgba_b64) = crate::json::json_get_string(payload, "rgbaBase64")
                    && !rgba_b64.is_empty()
                {
                    let width = crate::json::json_get_strict_u32(payload, "width")
                        .ok_or_else(|| "Missing image width".to_owned())?;
                    let height = crate::json::json_get_strict_u32(payload, "height")
                        .ok_or_else(|| "Missing image height".to_owned())?;
                    let rgba = platform_services::base64_decode(
                        &rgba_b64,
                        platform_services::MAX_CLIPBOARD_BYTES,
                    )?;
                    if self.runtime.non_interactive {
                        platform_services::rgba_to_dib(width, height, &rgba)?;
                        return Ok("dry-run".to_owned());
                    }
                    platform_services::clipboard_write_image_rgba(hwnd, width, height, &rgba)?;
                } else {
                    return Err("Missing image payload (rgbaBase64 or bmpBase64)".to_owned());
                }
                Ok(String::new())
            }
            WindowCommand::ClipboardClear => {
                if self.runtime.non_interactive {
                    return Ok("dry-run".to_owned());
                }
                platform_services::clipboard_clear(hwnd)?;
                Ok(String::new())
            }
            _ => unreachable!("routed non-clipboard command to clipboard handler"),
        }
    }

    fn handle_session_and_child_command(
        &self,
        command: WindowCommand,
        payload: &str,
        call_id: Option<AsyncCallId>,
    ) -> Result<String, String> {
        match command {
            WindowCommand::SessionListSiteData => {
                queue_request(
                    &self.ipc.pending_session_ops,
                    MAX_PENDING_IPC,
                    PendingSessionOp::ListSiteData { call_id },
                )?;
                self.runtime.waker.wake();
                Ok(self.ipc.cached_site_data_json.borrow().clone())
            }
            WindowCommand::SessionClearSiteData => {
                queue_request(
                    &self.ipc.pending_session_ops,
                    MAX_PENDING_IPC,
                    PendingSessionOp::ClearSiteData { call_id },
                )?;
                self.runtime.waker.wake();
                Ok("queued".to_owned())
            }
            WindowCommand::SessionClearCookies => {
                let session_only = payload.trim() == "session";
                queue_request(
                    &self.ipc.pending_session_ops,
                    MAX_PENDING_IPC,
                    PendingSessionOp::ClearCookies {
                        session_only,
                        call_id,
                    },
                )?;
                self.runtime.waker.wake();
                Ok("queued".to_owned())
            }
            WindowCommand::SessionClearCache => {
                queue_request(
                    &self.ipc.pending_session_ops,
                    MAX_PENDING_IPC,
                    PendingSessionOp::ClearCache { call_id },
                )?;
                self.runtime.waker.wake();
                Ok("queued".to_owned())
            }
            WindowCommand::OpenChildWindow => {
                let url_str = crate::json::json_get_string(payload, "url")
                    .unwrap_or_else(|| "about:blank".to_owned());
                if !bridge::allows_child_window_url(
                    &url_str,
                    self.security.initial_url.as_str(),
                    self.security.initial_file_dir.as_deref(),
                    self.security.dev_origin.as_ref(),
                ) {
                    return Err(format!("Blocked URL for child window: {url_str}"));
                }
                let url = Url::parse(&url_str)
                    .map_err(|err| format!("Invalid child window URL: {err}"))?;
                let title = crate::json::json_get_string(payload, "title")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| self.geometry.default_title.clone());
                let raw_w = crate::json::json_get_u32(payload, "width").unwrap_or(800) as i32;
                let raw_h = crate::json::json_get_u32(payload, "height").unwrap_or(600) as i32;
                let (width, height) = window_state::clamp_window_request_size(raw_w, raw_h);
                if self.runtime.non_interactive {
                    if call_id.is_some() {
                        return Err(
                            "Child windows cannot be opened in non-interactive mode".to_owned()
                        );
                    }
                    return Ok("dry-run".to_owned());
                }
                queue_request(
                    &self.ipc.pending_child_windows,
                    MAX_CHILD_WINDOWS,
                    PendingChildWindow::FromBridge {
                        origin_window: self.runtime.window.id(),
                        url,
                        title,
                        width,
                        height,
                        call_id,
                    },
                )?;
                self.runtime.waker.wake();
                Ok("queued".to_owned())
            }
            _ => unreachable!("routed non-session/child command to session/child handler"),
        }
    }

    fn handle_window_command_async(
        &self,
        call_id: AsyncCallId,
        command: WindowCommand,
        payload: &str,
        webview: &WebView,
    ) -> Result<String, String> {
        self.security
            .capabilities
            .check_window_command_name(command.as_str())?;
        match command {
            WindowCommand::DirectoryWatchStart
            | WindowCommand::DirectoryWatchPoll
            | WindowCommand::DirectoryWatchStop => {
                Err("directory watch operations require the synchronous bridge".to_owned())
            }
            WindowCommand::CapturePng
            | WindowCommand::ExportPdf
            | WindowCommand::SessionListSiteData
            | WindowCommand::SessionClearSiteData
            | WindowCommand::SessionClearCookies
            | WindowCommand::SessionClearCache
            | WindowCommand::OpenChildWindow => {
                self.handle_window_command(command, payload, Some(call_id), webview)
            }
            WindowCommand::DialogSelectFolder => {
                let title = if payload.trim().is_empty() {
                    "Select destination folder".to_owned()
                } else {
                    payload.trim().to_owned()
                };
                let hwnd = hwnd_of(&self.runtime.window);
                let non_interactive = self.runtime.non_interactive;
                self.spawn_async(call_id, move |_| {
                    embedder_ui::show_select_folder_dialog(hwnd, &title, non_interactive)
                        .map(|folder| folder.to_string_lossy().into_owned())
                        .ok_or_else(|| "cancelled".to_owned())
                })
            }
            WindowCommand::FileCopyTo => {
                if payload.len() > 4096 {
                    return Err("File copy request too large.".to_owned());
                }
                let token = crate::json::json_get_string(payload, "token")
                    .ok_or_else(|| "An authorized file token is required.".to_owned())?;
                let source = self.security.files.borrow().resolve_path(&token)?;
                let name = crate::json::json_get_string(payload, "name")
                    .or_else(|| {
                        source
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| "download.bin".to_owned());
                let suggested = platform_services::sanitize_suggested_filename(&name);
                let hwnd = hwnd_of(&self.runtime.window);
                let non_interactive = self.runtime.non_interactive;
                self.spawn_async(call_id, move |document| {
                    if !document.is_current() || non_interactive {
                        return Err("cancelled".to_owned());
                    }
                    let source = crate::transfer::open_source(&source)
                        .map_err(|error| format!("Cannot open authorized file: {error}"))?;
                    if !document.is_current() {
                        return Err("cancelled".to_owned());
                    }
                    let destination =
                        embedder_ui::show_save_file_dialog(hwnd, &suggested, &[], non_interactive)
                            .ok_or_else(|| "cancelled".to_owned())?;
                    crate::transfer::copy_new_file(source, &destination, || document.is_current())
                        .map_err(|error| format!("File copy failed: {error}"))?;
                    Ok(destination
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or(suggested))
                })
            }
            WindowCommand::SafeStorageEncrypt => {
                if payload.len() > MAX_CAPABILITY_FILE_BYTES {
                    return Err("Encrypted payload is too large".to_owned());
                }
                let text = payload.to_owned();
                self.spawn_async(call_id, move |_| {
                    platform_services::dpapi_encrypt(text.as_bytes())
                        .map(|encrypted| platform_services::base64_encode(&encrypted))
                })
            }
            WindowCommand::SafeStorageDecrypt => {
                let max_encoded_size = 4 * MAX_CAPABILITY_FILE_BYTES.div_ceil(3);
                if payload.len() > max_encoded_size {
                    return Err("Encrypted payload is too large".to_owned());
                }
                let encoded = payload.to_owned();
                self.spawn_async(call_id, move |_| {
                    let ciphertext =
                        platform_services::base64_decode(&encoded, MAX_CAPABILITY_FILE_BYTES)?;
                    let plaintext = platform_services::dpapi_decrypt(&ciphertext)?;
                    String::from_utf8(plaintext)
                        .map_err(|_| "Decrypted payload is not valid UTF-8".to_owned())
                })
            }
            WindowCommand::ShowNativeMenu => {
                if payload.len() > crate::native_menu::MAX_PAYLOAD_BYTES {
                    return Err("native menu payload exceeds the size limit".to_owned());
                }
                self.queue_async(
                    PendingAsyncTask::Window {
                        call_id,
                        command,
                        payload: payload.to_owned(),
                        parse_json: true,
                    },
                    payload.len(),
                )
            }
            other => {
                let parse_json = matches!(
                    other,
                    WindowCommand::DialogOpenFile | WindowCommand::ClipboardReadImage
                );
                self.queue_async(
                    PendingAsyncTask::Window {
                        call_id,
                        command: other,
                        payload: payload.to_owned(),
                        parse_json,
                    },
                    payload.len(),
                )
            }
        }
    }

    /// Resize the window to a presentation, restore its saved position, and
    /// let the page follow along.
    fn apply_presentation(
        &self,
        webview: &WebView,
        presentation: Presentation,
    ) -> Result<(), String> {
        if !self.platform.presentations {
            return Err("Presentation switching is disabled for this application".to_owned());
        }
        // The pending position still belongs to the old presentation.
        self.flush_pending_move(true);
        let size = presentation.size();
        if let Some(applied) = self.runtime.window.request_inner_size(LogicalSize::new(
            f64::from(size.width),
            f64::from(size.height),
        )) {
            // The size was applied synchronously; keep Servo in sync now
            // instead of waiting for a Resized event that may not come.
            self.geometry.last_inner_size.set(applied);
            webview.resize(applied);
        }
        let restore = self
            .runtime
            .handler
            .borrow_mut()
            .on_presentation_changed(presentation);
        if let Some(position) = restore
            && logical_rect_visible(&self.runtime.window, position, size)
        {
            self.geometry
                .move_debounce
                .suppress_for_grace(Instant::now());
            self.runtime
                .window
                .set_outer_position(LogicalPosition::new(position.x, position.y));
        }
        let data = format!("\"{}\"", presentation.config_value());
        webview.evaluate_javascript(bridge::dispatch_script("presentation", &data), |_| {});
        Ok(())
    }
}

impl WebViewDelegate for Delegate {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        let monitor_size = self
            .runtime
            .window
            .current_monitor()
            .or_else(|| self.runtime.window.primary_monitor())
            .map(|monitor| {
                let size = monitor.size();
                (size.width, size.height)
            });
        let outer_pos = self.runtime.window.outer_position().unwrap_or_default();
        let outer_size = self.runtime.window.outer_size();
        let rects = window_state::compute_screen_geometry(
            monitor_size,
            (outer_pos.x, outer_pos.y),
            (outer_size.width, outer_size.height),
        );
        Some(ScreenGeometry {
            size: DeviceIntSize::new(rects.screen_width, rects.screen_height),
            available_size: DeviceIntSize::new(rects.available_width, rects.available_height),
            window_rect: DeviceIntRect::from_origin_and_size(
                DeviceIntPoint::new(rects.window_x, rects.window_y),
                DeviceIntSize::new(rects.window_width, rects.window_height),
            ),
        })
    }

    fn notify_new_frame_ready(&self, _: WebView) {
        self.runtime.window.request_redraw();
    }

    fn notify_animating_changed(&self, _: WebView, animating: bool) {
        self.geometry.animating.set(animating);
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        match status {
            LoadStatus::Started | LoadStatus::Stopped => self.revoke_document_access(),
            LoadStatus::Complete => self.runtime.waker.wake(),
            LoadStatus::HeadParsed => {}
        }
    }

    fn notify_page_title_changed(&self, _webview: WebView, title: Option<String>) {
        if self.geometry.explicit_title.borrow().is_none() {
            let title = title
                .as_deref()
                .map(|title| bridge::sanitize_window_title(title, &self.geometry.default_title));
            self.runtime
                .window
                .set_title(title.as_deref().unwrap_or(&self.geometry.default_title));
        }
    }

    fn notify_cursor_changed(&self, _: WebView, cursor: Cursor) {
        input::set_cursor(&self.runtime.window, cursor);
    }

    fn notify_crashed(&self, webview: WebView, reason: String, backtrace: Option<String>) {
        self.revoke_document_access();
        eprintln!("[webview crashed] {reason}");
        if let Some(ref bt) = backtrace {
            eprintln!("{bt}");
        }
        let url_str = webview.url().map(|u| u.to_string()).unwrap_or_default();
        let report = platform_services::CrashReport::new(
            &self.geometry.default_title,
            &url_str,
            "webview-crashed",
            &reason,
            backtrace,
        );
        if let Ok(path) = platform_services::write_crash_report(&self.runtime.crash_dir, &report) {
            eprintln!("[crash-report] wrote {}", path.display());
        }
    }

    fn notify_closed(&self, _: WebView) {
        self.revoke_document_access();
        self.lifecycle.close_in_progress.set(false);
        self.lifecycle.close_started_at.set(None);
        self.lifecycle.should_exit.set(true);
        self.runtime.waker.wake();
    }

    fn request_create_new(&self, _parent_webview: WebView, request: CreateNewWebViewRequest) {
        if !self.security.capabilities.allow_child_windows {
            eprintln!("[security] child window creation denied by app capability policy");
            return;
        }
        if self.runtime.non_interactive {
            return;
        }
        match queue_request(
            &self.ipc.pending_child_windows,
            MAX_CHILD_WINDOWS,
            PendingChildWindow::FromServoRequest(request),
        ) {
            Ok(()) => self.runtime.waker.wake(),
            Err(err) => eprintln!("[child window] {err}"),
        }
    }

    /// Navigation guard (Milestone B + Stage 1 `--dev-url` loopback origin):
    /// Draconium apps are confined strictly to their initial origin (and
    /// canonicalized initial directory when launched from `file://`).
    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        if bridge::allows_navigation_for_origin_with_fs(
            request.url.as_str(),
            self.security.initial_url.as_str(),
            self.security.initial_file_dir.as_deref(),
            self.security.dev_origin.as_ref(),
        ) {
            self.revoke_document_access();
            request.allow();
        } else {
            request.deny();
        }
    }

    /// Default-deny permission policy (Milestone C): local apps do not get
    /// camera/microphone/geolocation/notification permissions silently.
    fn request_permission(&self, _: WebView, request: PermissionRequest) {
        eprintln!(
            "[permission denied] {:?} (local Draconium default policy)",
            request.feature()
        );
        request.deny();
    }

    fn request_move_to(&self, _: WebView, point: DeviceIntPoint) {
        if !self.security.capabilities.allow_window_sizing {
            return;
        }
        let size = self.runtime.window.outer_size();
        if physical_rect_visible(
            &self.runtime.window,
            point.x,
            point.y,
            size.width,
            size.height,
        ) {
            self.geometry
                .move_debounce
                .suppress_for_grace(Instant::now());
            self.runtime
                .window
                .set_outer_position(PhysicalPosition::new(point.x, point.y));
        }
    }

    fn request_resize_to(&self, webview: WebView, requested_outer_size: DeviceIntSize) {
        if !self.security.capabilities.allow_window_sizing {
            return;
        }
        let (width, height) = window_state::clamp_window_request_size(
            requested_outer_size.width,
            requested_outer_size.height,
        );
        if let Some(applied) = self
            .runtime
            .window
            .request_inner_size(PhysicalSize::new(width, height))
        {
            self.geometry.last_inner_size.set(applied);
            webview.resize(applied);
        }
    }

    /// Forward desktop notification requests from the WebView to the tray
    /// balloon (`NIF_INFO`) or host stderr fallback.
    fn show_notification(&self, _: WebView, notification: Notification) {
        self.deliver_notification(&notification.title, &notification.body);
    }

    /// Forward page console output and uncaught JS errors to the host log
    /// (Milestone C). Servo reports uncaught exceptions at Error level.
    fn show_console_message(&self, _: WebView, level: ConsoleLogLevel, message: String) {
        eprintln!("[console {level:?}] {message}");
    }

    fn show_embedder_control(&self, webview: WebView, control: EmbedderControl) {
        let hwnd = hwnd_of(&self.runtime.window);
        match control {
            EmbedderControl::InputMethod(input_method) => {
                self.input_ui.input_method.set(Some(input_method.id()));
                let rect = input_method.position();
                self.runtime.window.set_ime_allowed(true);
                self.runtime.window.set_ime_cursor_area(
                    PhysicalPosition::new(rect.min.x, rect.min.y),
                    PhysicalSize::new(rect.width(), rect.height()),
                );
            }
            EmbedderControl::SimpleDialog(SimpleDialog::Prompt(mut prompt)) => {
                // Privileged `dn-window:` and async commands require the per-launch
                // session token closed inside the frozen preload bridge, and are
                // checked against the trusted initial origin (plus populated
                // WebView history URL when available) and the `Capabilities` ACL.
                let same_origin = self.is_active_page_origin(&webview);
                let reply = if !same_origin {
                    Err("Native bridge is unavailable for this origin".to_owned())
                } else {
                    match bridge::classify_command(prompt.message(), &self.security.session_token) {
                        BridgeCommand::Window(command) => self.handle_window_command(
                            command,
                            prompt.current_value(),
                            None,
                            &webview,
                        ),
                        BridgeCommand::WindowAsync { call_id, command } => self
                            .handle_window_command_async(
                                call_id,
                                command,
                                prompt.current_value(),
                                &webview,
                            ),
                        BridgeCommand::AppAsync { call_id, command } => {
                            match self.security.capabilities.check_app_command(command) {
                                Ok(()) => {
                                    let payload = prompt.current_value();
                                    self.queue_async(
                                        PendingAsyncTask::App {
                                            call_id,
                                            command: command.to_owned(),
                                            payload: payload.to_owned(),
                                        },
                                        command.len() + payload.len(),
                                    )
                                }
                                Err(err) => Err(err),
                            }
                        }
                        BridgeCommand::Rejected(err) => Err(err),
                        BridgeCommand::App(cmd) => {
                            match self.security.capabilities.check_app_command(cmd) {
                                Ok(()) => self
                                    .runtime
                                    .handler
                                    .borrow_mut()
                                    .handle_request(cmd, prompt.current_value()),
                                Err(err) => Err(err),
                            }
                        }
                    }
                };
                let encoded = match reply {
                    Ok(data) => format!("ok:{data}"),
                    Err(err) => format!("err:{err}"),
                };
                prompt.set_current_value(&encoded);
                prompt.confirm();
            }
            EmbedderControl::SimpleDialog(SimpleDialog::Alert(alert)) => {
                embedder_ui::show_alert(
                    hwnd,
                    &self.geometry.default_title,
                    alert.message(),
                    self.runtime.non_interactive,
                );
                alert.confirm();
            }
            EmbedderControl::SimpleDialog(SimpleDialog::Confirm(confirm)) => {
                if embedder_ui::show_confirm(
                    hwnd,
                    &self.geometry.default_title,
                    confirm.message(),
                    self.runtime.non_interactive,
                ) {
                    confirm.confirm();
                } else {
                    confirm.dismiss();
                }
            }
            EmbedderControl::SelectElement(mut select) => {
                let mut selected = select.selected_options();
                let mut entries = Vec::<PopupMenuEntry>::new();
                let mut option_ids = Vec::<usize>::new();
                for item in select.options() {
                    match item {
                        SelectElementOptionOrOptgroup::Option(option) => {
                            option_ids.push(option.id);
                            let menu_id = option_ids.len() as u32;
                            entries.push(PopupMenuEntry::item(
                                menu_id,
                                option.label.clone(),
                                !option.is_disabled,
                                selected.contains(&option.id),
                            ));
                        }
                        SelectElementOptionOrOptgroup::Optgroup { label, options } => {
                            if !entries.is_empty() {
                                entries.push(PopupMenuEntry::separator());
                            }
                            entries.push(PopupMenuEntry::item(0, label.clone(), false, false));
                            for option in options {
                                option_ids.push(option.id);
                                let menu_id = option_ids.len() as u32;
                                entries.push(PopupMenuEntry::item(
                                    menu_id,
                                    format!("  {}", option.label),
                                    !option.is_disabled,
                                    selected.contains(&option.id),
                                ));
                            }
                        }
                    }
                }
                let pos = select.position();
                if let Some(menu_id) = embedder_ui::show_popup_menu(
                    hwnd,
                    pos.min.x,
                    pos.max.y,
                    &entries,
                    self.runtime.non_interactive,
                ) && let Some(&option_id) = option_ids.get(menu_id.saturating_sub(1) as usize)
                {
                    if select.allow_select_multiple() {
                        if let Some(idx) = selected.iter().position(|&id| id == option_id) {
                            selected.remove(idx);
                        } else {
                            selected.push(option_id);
                        }
                    } else {
                        selected = vec![option_id];
                    }
                    select.select(selected);
                }
                select.submit();
            }
            EmbedderControl::ContextMenu(menu) => {
                let mut entries = Vec::<PopupMenuEntry>::new();
                let mut actions = Vec::<ContextMenuAction>::new();
                for item in menu.items() {
                    match item {
                        ContextMenuItem::Separator => entries.push(PopupMenuEntry::separator()),
                        ContextMenuItem::Item {
                            label,
                            action,
                            enabled,
                        } => {
                            actions.push(*action);
                            let menu_id = actions.len() as u32;
                            entries.push(PopupMenuEntry::item(
                                menu_id,
                                label.clone(),
                                *enabled,
                                false,
                            ));
                        }
                    }
                }
                let pos = menu.position();
                if let Some(menu_id) = embedder_ui::show_popup_menu(
                    hwnd,
                    pos.min.x,
                    pos.min.y,
                    &entries,
                    self.runtime.non_interactive,
                ) && let Some(&action) = actions.get(menu_id.saturating_sub(1) as usize)
                {
                    menu.select(action);
                } else {
                    menu.dismiss();
                }
            }
            EmbedderControl::FilePicker(mut picker) => {
                if !self.security.capabilities.allow_file_dialogs {
                    picker.dismiss();
                    return;
                }
                if picker.select_directory() {
                    if let Some(path) = embedder_ui::show_select_folder_dialog(
                        hwnd,
                        "Select folder",
                        self.runtime.non_interactive,
                    ) {
                        picker.select(&[path]);
                        picker.submit();
                    } else {
                        picker.dismiss();
                    }
                    return;
                }
                let extensions: Vec<String> = picker
                    .filter_patterns()
                    .iter()
                    .map(|pattern| pattern.0.clone())
                    .collect();
                match embedder_ui::show_open_file_dialog(
                    hwnd,
                    &extensions,
                    picker.allow_select_multiple(),
                    self.runtime.non_interactive,
                ) {
                    Ok(Some(paths)) => {
                        picker.select(&paths);
                        picker.submit();
                    }
                    Ok(None) => picker.dismiss(),
                    Err(err) => {
                        embedder_ui::show_alert(
                            hwnd,
                            &self.geometry.default_title,
                            &err,
                            self.runtime.non_interactive,
                        );
                        picker.dismiss();
                    }
                }
            }
            EmbedderControl::ColorPicker(mut picker) => {
                let initial = picker
                    .current_color()
                    .map(|c| (c.red, c.green, c.blue))
                    .unwrap_or((0, 0, 0));
                if let Some((red, green, blue)) =
                    embedder_ui::show_color_picker(hwnd, initial, self.runtime.non_interactive)
                {
                    picker.select(Some(RgbColor { red, green, blue }));
                }
                picker.submit();
            }
            EmbedderControl::Tooltip(tooltip) => {
                // Native tracking tooltips are only implemented on Windows.
                #[cfg(not(target_os = "windows"))]
                let _ = tooltip;
                #[cfg(target_os = "windows")]
                if self.input_ui.native_tooltips && !self.runtime.non_interactive {
                    self.dismiss_native_tooltip();
                    if let Some(popup) = crate::native_tooltip::NativeTooltip::show(
                        hwnd,
                        &tooltip.text,
                        self.runtime.window.scale_factor(),
                    ) {
                        *self.input_ui.tooltip.borrow_mut() = Some((tooltip.id, popup));
                    }
                }
            }
        }
    }

    fn hide_embedder_control(&self, _: WebView, id: EmbedderControlId) {
        #[cfg(target_os = "windows")]
        {
            let matches = self
                .input_ui
                .tooltip
                .borrow()
                .as_ref()
                .is_some_and(|(current, _)| *current == id);
            if matches {
                self.dismiss_native_tooltip();
            }
        }
        if self.input_ui.input_method.get() == Some(id) {
            self.input_ui.input_method.set(None);
            self.runtime.window.set_ime_allowed(false);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReloadShortcut {
    None,
    Reload,
    HardReload,
}

fn classify_reload_shortcut(
    allow_reload_shortcuts: bool,
    composing: bool,
    modifiers: ModifiersState,
    logical_key: &WinitKey,
) -> ReloadShortcut {
    if !allow_reload_shortcuts || composing || modifiers.alt_key() || modifiers.super_key() {
        return ReloadShortcut::None;
    }
    let is_f5 = matches!(logical_key, WinitKey::Named(WinitNamedKey::F5));
    let is_r = matches!(
        logical_key,
        WinitKey::Character(text) if text.eq_ignore_ascii_case("r")
    );
    if (is_f5 && modifiers.control_key())
        || (modifiers.control_key() && modifiers.shift_key() && is_r)
    {
        ReloadShortcut::HardReload
    } else if (is_f5 && !modifiers.control_key()) || (modifiers.control_key() && is_r) {
        ReloadShortcut::Reload
    } else {
        ReloadShortcut::None
    }
}

fn handle_keyboard_input(
    webview: &WebView,
    delegate: &Delegate,
    event: &KeyEvent,
    modifiers: ModifiersState,
    composing: bool,
    is_synthetic: bool,
) {
    if delegate.handle_fullscreen_shortcut(webview, event, modifiers, composing, is_synthetic) {
        return;
    }
    let reload = classify_reload_shortcut(
        delegate.input_ui.allow_reload_shortcuts,
        composing,
        modifiers,
        &event.logical_key,
    );
    if reload != ReloadShortcut::None {
        if event.state == ElementState::Pressed && !event.repeat && !is_synthetic {
            match reload {
                ReloadShortcut::Reload => delegate.lifecycle.reload_requested.set(true),
                ReloadShortcut::HardReload => delegate.lifecycle.hard_reload_requested.set(true),
                ReloadShortcut::None => {}
            }
        }
        return;
    }
    let zoom = if !composing
        && modifiers.control_key()
        && !modifiers.alt_key()
        && !modifiers.super_key()
    {
        match &event.logical_key {
            WinitKey::Character(text) if matches!(text.as_str(), "+" | "=") => Some(1),
            WinitKey::Character(text) if text.as_str() == "-" => Some(-1),
            WinitKey::Character(text) if text.as_str() == "0" => Some(0),
            _ => None,
        }
    } else {
        None
    };
    if let Some(delta) = zoom {
        if event.state == ElementState::Pressed && !is_synthetic {
            let next = if delta == 0 {
                1.0
            } else {
                window_state::step_zoom(webview.page_zoom(), delta)
            };
            webview.set_page_zoom(next);
        }
        return;
    }
    webview.notify_input_event(InputEvent::Keyboard(input::keyboard_event(
        event, modifiers, composing,
    )));
}

fn request_close(webview: &WebView, delegate: &Rc<Delegate>) {
    if delegate.lifecycle.allow_async_close {
        delegate.lifecycle.exit_requested.set(true);
        delegate.runtime.waker.wake();
        return;
    }
    if delegate.lifecycle.close_in_progress.get() || delegate.lifecycle.should_exit.get() {
        return;
    }
    delegate.flush_pending_move(true);
    delegate.lifecycle.close_in_progress.set(true);
    let started = Instant::now();
    delegate.lifecycle.close_started_at.set(Some(started));
    let delegate_cb = delegate.clone();
    webview.evaluate_javascript(BEFORE_CLOSE_SCRIPT, move |result| {
        if delegate_cb.lifecycle.close_started_at.get() != Some(started) {
            return;
        }
        delegate_cb.lifecycle.close_started_at.set(None);
        delegate_cb.lifecycle.close_in_progress.set(false);
        if matches!(result, Ok(JSValue::Boolean(true))) {
            delegate_cb.lifecycle.should_exit.set(true);
        } else if let Err(err) = result {
            eprintln!("[window] Before-close hook failed: {err:?}");
        }
        delegate_cb.runtime.waker.wake();
    });
}

/// Reload the page through the same before-close hook as closing, so an
/// app with unsaved state (the memo's autosave window) can flush first and
/// veto a reload that would discard it.
fn handle_reload_requests(webview: &WebView, delegate: &Rc<Delegate>, servo: &Servo) {
    let hard = delegate.lifecycle.hard_reload_requested.replace(false);
    let normal = delegate.lifecycle.reload_requested.replace(false);
    if !hard && !normal {
        return;
    }
    if delegate.lifecycle.reload_in_progress.get()
        || delegate.lifecycle.close_in_progress.get()
        || delegate.lifecycle.exit_requested.get()
        || delegate.lifecycle.should_exit.get()
    {
        return;
    }
    delegate.flush_pending_move(true);
    delegate.lifecycle.reload_in_progress.set(true);
    let delegate_cb = delegate.clone();
    let webview_cb = webview.clone();
    let servo_cb = hard.then(|| servo.clone());
    webview.evaluate_javascript(BEFORE_CLOSE_SCRIPT, move |result| {
        delegate_cb.lifecycle.reload_in_progress.set(false);
        if matches!(result, Ok(JSValue::Boolean(true)))
            && !delegate_cb.lifecycle.should_exit.get()
            && !delegate_cb.lifecycle.close_in_progress.get()
        {
            if let Some(servo) = servo_cb {
                servo.network_manager().clear_cache();
            }
            webview_cb.reload();
        } else if let Err(err) = result {
            eprintln!("[window] Before-reload hook failed: {err:?}");
        }
        delegate_cb.runtime.waker.wake();
    });
}

fn async_quit_pending(delegate: &Delegate) -> bool {
    delegate
        .lifecycle
        .controller
        .current()
        .is_some_and(|attempt| attempt.action == LifecycleAction::Quit)
}

fn begin_async_lifecycle(webview: &WebView, delegate: &Rc<Delegate>, action: LifecycleAction) {
    let Some(attempt) = delegate.lifecycle.controller.begin(action, Instant::now()) else {
        return;
    };
    if webview.load_status() != LoadStatus::Complete || !delegate.is_active_page_origin(webview) {
        delegate.lifecycle.controller.deny();
        return;
    }
    delegate.flush_pending_move(true);
    let delegate_cb = delegate.clone();
    webview.evaluate_javascript(lifecycle::install_script(attempt), move |result| {
        let phase = if matches!(result, Ok(JSValue::Boolean(true))) {
            LifecyclePhase::Waiting
        } else {
            LifecyclePhase::Denied
        };
        delegate_cb
            .lifecycle
            .controller
            .transition(attempt, phase, Instant::now());
        delegate_cb.runtime.waker.wake();
    });
}

fn poll_async_lifecycle(webview: &WebView, delegate: &Rc<Delegate>) {
    let now = Instant::now();
    delegate.lifecycle.controller.expire(now);
    let Some(attempt) = delegate.lifecycle.controller.current() else {
        return;
    };
    if webview.load_status() != LoadStatus::Complete || !delegate.is_active_page_origin(webview) {
        delegate.lifecycle.controller.deny();
        return;
    }
    if attempt.phase != LifecyclePhase::Waiting {
        return;
    }
    delegate
        .lifecycle
        .controller
        .transition(attempt, LifecyclePhase::Reading, now);
    let Some(reading) = delegate.lifecycle.controller.current() else {
        return;
    };
    if reading.phase != LifecyclePhase::Reading {
        return;
    }
    let delegate_cb = delegate.clone();
    webview.evaluate_javascript(lifecycle::read_script(attempt), move |result| {
        let phase = match result {
            Ok(JSValue::String(value)) if value == "allowed" => LifecyclePhase::Allowed,
            Ok(JSValue::String(value)) if value == "waiting" => LifecyclePhase::Waiting,
            _ => LifecyclePhase::Denied,
        };
        delegate_cb
            .lifecycle
            .controller
            .transition(reading, phase, Instant::now());
        if phase != LifecyclePhase::Waiting {
            delegate_cb.runtime.waker.wake();
        }
    });
}

fn cancel_async_lifecycle(webview: &WebView, delegate: &Delegate) {
    let pending = delegate.lifecycle.controller.current();
    delegate.lifecycle.controller.clear();
    if let Some(attempt) = pending
        && webview.load_status() == LoadStatus::Complete
        && delegate.is_active_page_origin(webview)
    {
        webview.evaluate_javascript(lifecycle::cancel_script(attempt), |_| {});
    }
}

fn process_individual_lifecycle(webview: &WebView, delegate: &Rc<Delegate>, servo: &Servo) {
    let close = delegate.lifecycle.exit_requested.replace(false);
    let hard = delegate.lifecycle.hard_reload_requested.replace(false);
    let reload = delegate.lifecycle.reload_requested.replace(false);
    if delegate.lifecycle.should_exit.get() {
        return;
    }
    if delegate.lifecycle.controller.current().is_none() {
        if close {
            begin_async_lifecycle(webview, delegate, LifecycleAction::Close);
        } else if hard || reload {
            let action = if hard {
                LifecycleAction::HardReload
            } else {
                LifecycleAction::Reload
            };
            begin_async_lifecycle(webview, delegate, action);
        }
    }
    poll_async_lifecycle(webview, delegate);
    let Some(attempt) = delegate.lifecycle.controller.current() else {
        return;
    };
    match attempt.phase {
        LifecyclePhase::Allowed => {
            delegate.lifecycle.controller.clear();
            delegate.revoke_document_access();
            match attempt.action {
                LifecycleAction::Close => delegate.lifecycle.should_exit.set(true),
                LifecycleAction::HardReload => {
                    servo.network_manager().clear_cache();
                    webview.reload();
                }
                LifecycleAction::Reload => webview.reload(),
                LifecycleAction::Quit => {}
            }
        }
        LifecyclePhase::Denied => cancel_async_lifecycle(webview, delegate),
        _ => {}
    }
}

fn handle_async_lifecycle(state: &State) {
    let primary = &state.delegate;
    let quit = primary.lifecycle.exit_requested.replace(false);
    if quit
        && !primary.lifecycle.should_exit.get()
        && primary.lifecycle.controller.current().is_none()
        && state
            .child_windows
            .iter()
            .all(|child| child.delegate.lifecycle.controller.current().is_none())
    {
        begin_async_lifecycle(&state.webview, primary, LifecycleAction::Quit);
        for child in &state.child_windows {
            begin_async_lifecycle(&child.webview, &child.delegate, LifecycleAction::Quit);
        }
    }
    if async_quit_pending(primary) {
        // Repeated close/reload requests during a save are coalesced.
        let views = std::iter::once((primary, &state.webview)).chain(
            state
                .child_windows
                .iter()
                .map(|child| (&child.delegate, &child.webview)),
        );
        let mut all_allowed = true;
        let mut denied = false;
        for (delegate, webview) in views.clone() {
            delegate.lifecycle.exit_requested.set(false);
            delegate.lifecycle.reload_requested.set(false);
            delegate.lifecycle.hard_reload_requested.set(false);
            poll_async_lifecycle(webview, delegate);
            let phase = delegate
                .lifecycle
                .controller
                .current()
                .map(|attempt| attempt.phase);
            all_allowed &=
                phase == Some(LifecyclePhase::Allowed) && !delegate.lifecycle.should_exit.get();
            denied |= phase == Some(LifecyclePhase::Denied) || delegate.lifecycle.should_exit.get();
        }
        if denied {
            for (delegate, webview) in views {
                cancel_async_lifecycle(webview, delegate);
            }
            // Wake to process child openings held until the quit decision.
            primary.runtime.waker.wake();
        } else if all_allowed {
            for (delegate, _) in views {
                delegate.lifecycle.controller.clear();
                delegate.revoke_document_access();
            }
            primary.lifecycle.should_exit.set(true);
        }
    } else {
        process_individual_lifecycle(&state.webview, primary, &state.servo);
        for child in &state.child_windows {
            process_individual_lifecycle(&child.webview, &child.delegate, &state.servo);
        }
    }
    // JS evaluation callbacks and app IPC remain serviceable during a save.
    if primary.lifecycle.controller.current().is_some()
        || state
            .child_windows
            .iter()
            .any(|child| child.delegate.lifecycle.controller.current().is_some())
    {
        state.servo.spin_event_loop();
    }
}

fn target_delegate_and_webview(
    state: &State,
    target: WindowId,
) -> Option<(&Rc<Delegate>, &WebView)> {
    if state.delegate.runtime.window.id() == target {
        Some((&state.delegate, &state.webview))
    } else {
        state
            .child_windows
            .iter()
            .find(|child| child.window_id == target)
            .map(|child| (&child.delegate, &child.webview))
    }
}

fn dispatch_window_messages(state: &State) -> bool {
    let broker = &state.delegate.ipc.window_messages;
    let mut dispatched = false;
    loop {
        let Some(message) = broker.borrow_mut().pop() else {
            return dispatched;
        };
        let Some((sender, source)) = target_delegate_and_webview(state, message.from.window) else {
            continue;
        };
        let Some((recipient, target)) = target_delegate_and_webview(state, message.to.window)
        else {
            continue;
        };
        if !sender.accepts_window_messages(source)
            || !recipient.accepts_window_messages(target)
            || !sender
                .security
                .capabilities
                .permits_window_message_topic(&message.topic)
            || !recipient
                .security
                .capabilities
                .permits_window_message_topic(&message.topic)
        {
            continue;
        }
        // Both endpoints must remain inside the app's primary trust root.
        let root = &state.delegate;
        let in_root = |webview: &WebView| {
            webview.url().is_some_and(|url| {
                bridge::allows_navigation_for_origin_with_fs(
                    url.as_str(),
                    root.security.initial_url.as_str(),
                    root.security.initial_file_dir.as_deref(),
                    root.security.dev_origin.as_ref(),
                )
            })
        };
        if !in_root(source) || !in_root(target) {
            continue;
        }
        let Some(script) = bridge::window_message_script(
            recipient.security.initial_url.as_str(),
            &message.to.scope,
            &message.from.id,
            &message.topic,
            &message.json,
        ) else {
            continue;
        };
        target.evaluate_javascript(script, |_| {});
        dispatched = true;
    }
}

fn deliver_async_reply(
    delegate: &Delegate,
    webview: &WebView,
    call_id: AsyncCallId,
    ok: bool,
    payload: &str,
    is_json: bool,
) {
    if !delegate.is_active_page_origin(webview) {
        return;
    }
    if let Some(script) = bridge::resolve_async_script_for_origin(
        delegate.security.initial_url.as_str(),
        call_id,
        ok,
        payload,
        is_json,
    ) {
        webview.evaluate_javascript(script, |_| {});
    }
}

fn send_async_reply(
    waker: &Waker,
    target_window: WindowId,
    call_id: AsyncCallId,
    ok: bool,
    payload: String,
    is_json: bool,
) {
    // Event loop already closed before async worker reply arrived.
    let _ = waker.0.send_event(HostEvent::AsyncIpcReply {
        target_window,
        call_id,
        ok,
        payload,
        is_json,
    });
}

fn start_capture(delegate: &Delegate, webview: &WebView, pending: PendingCapture) -> bool {
    let waker = delegate.runtime.waker.clone();
    let target_window = delegate.runtime.window.id();
    let PendingCapture {
        format,
        suggested,
        call_id,
    } = pending;
    let finish = move |reply_result: Result<String, String>| {
        let event_json = match &reply_result {
            Ok(name) => format!(r#"{{"ok":true,"name":{}}}"#, crate::json::json_string(name)),
            Err(err) => format!(
                r#"{{"ok":false,"error":{}}}"#,
                crate::json::json_string(err)
            ),
        };
        // Event loop already closed before capture completion arrived.
        let _ = waker.0.send_event(HostEvent::CaptureFinished {
            target_window,
            call_id,
            event_json,
            reply_result,
        });
    };
    delegate.ipc.capture_in_progress.set(true);
    let slot = match delegate.ipc.async_workers.try_reserve() {
        Ok(slot) => slot,
        Err(err) => {
            finish(Err(err));
            return false;
        }
    };
    let ext = match format {
        CaptureFormat::Png => "png",
        CaptureFormat::Pdf => "pdf",
    };
    let Some(dest) = embedder_ui::show_save_file_dialog(
        hwnd_of(&delegate.runtime.window),
        &suggested,
        &[ext.to_owned()],
        delegate.runtime.non_interactive,
    ) else {
        finish(Err("cancelled".to_owned()));
        return false;
    };
    webview.take_screenshot(None, move |capture| match capture {
        Ok(image) => {
            let finish_on_worker = finish.clone();
            let worker = std::thread::Builder::new()
                .name("draconium-capture".to_owned())
                .spawn(move || {
                    let saved = match format {
                        CaptureFormat::Png => image
                            .save(&dest)
                            .map_err(|err| format!("Failed to save PNG: {err}")),
                        CaptureFormat::Pdf => platform_services::encode_rgba_as_raster_pdf(
                            image.width(),
                            image.height(),
                            image.as_raw(),
                        )
                        .and_then(|pdf| {
                            std::fs::write(&dest, &pdf)
                                .map_err(|err| format!("Failed to save PDF: {err}"))
                        }),
                    };
                    drop(slot);
                    finish_on_worker(saved.map(|()| {
                        dest.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or(suggested)
                    }));
                });
            if let Err(err) = worker {
                finish(Err(format!("Failed to start capture save worker: {err}")));
            }
        }
        Err(err) => finish(Err(format!("Capture failed: {err:?}"))),
    });
    true
}

fn spawn_child_window(
    event_loop: &ActiveEventLoop,
    state: &mut State,
    pending: PendingChildWindow,
) {
    if state.child_windows.len() >= MAX_CHILD_WINDOWS {
        if let PendingChildWindow::FromBridge {
            origin_window,
            call_id: Some(cid),
            ..
        } = pending
        {
            send_async_reply(
                &state.delegate.runtime.waker,
                origin_window,
                cid,
                false,
                "Child window limit reached".to_owned(),
                false,
            );
        }
        return;
    }

    let (origin_and_call_id, title_owned, width, height, child_initial_url) = match &pending {
        PendingChildWindow::FromBridge {
            origin_window,
            url,
            title,
            width,
            height,
            call_id,
        } => (
            call_id.map(|cid| (*origin_window, cid)),
            title.clone(),
            *width,
            *height,
            url.clone(),
        ),
        PendingChildWindow::FromServoRequest(_) => (
            None,
            state.delegate.geometry.default_title.clone(),
            800,
            600,
            state.delegate.security.initial_url.clone(),
        ),
    };
    let send_open_err = |reason: &str| {
        if let Some((origin_window, cid)) = origin_and_call_id {
            send_async_reply(
                &state.delegate.runtime.waker,
                origin_window,
                cid,
                false,
                reason.to_owned(),
                false,
            );
        }
    };

    let attributes = Window::default_attributes()
        .with_title(&title_owned)
        .with_inner_size(LogicalSize::new(f64::from(width), f64::from(height)))
        .with_decorations(true)
        .with_visible(true);
    let Ok(window) = event_loop.create_window(attributes) else {
        send_open_err("Failed to create child window");
        return;
    };
    let window = Rc::new(window);
    let window_id = window.id();
    let dark = state.delegate.platform.dark_theme.get();
    platform_services::apply_dwm_dark_mode(hwnd_of(&window), dark);

    let Ok(display_handle) = event_loop.display_handle() else {
        send_open_err("Failed to acquire display handle");
        return;
    };
    let Ok(win_handle) = window.window_handle() else {
        send_open_err("Failed to acquire window handle");
        return;
    };
    let Ok(rc) = WindowRenderingContext::new(display_handle, win_handle, window.inner_size())
    else {
        send_open_err("Failed to create rendering context");
        return;
    };
    let child_rc = Rc::new(rc);
    if let Err(err) = child_rc.make_current() {
        send_open_err(&format!(
            "Failed to activate child window rendering context: {err:?}"
        ));
        return;
    }

    let child_file_dir = bridge::resolve_initial_file_dir(child_initial_url.as_str());
    let child_ucm = Rc::new(UserContentManager::new(&state.servo));
    child_ucm.add_script(Rc::new(UserScript::new(
        bridge::render_preload_script_for_origin(
            &state.delegate.security.session_token,
            child_initial_url.as_str(),
        ),
        None,
    )));

    let child_delegate = Rc::new(Delegate {
        runtime: HostRuntime {
            window: window.clone(),
            waker: state.delegate.runtime.waker.clone(),
            handler: state.delegate.runtime.handler.clone(),
            crash_dir: state.delegate.runtime.crash_dir.clone(),
            non_interactive: state.delegate.runtime.non_interactive,
        },
        security: SecurityContext {
            session_token: state.delegate.security.session_token.clone(),
            capabilities: state.delegate.security.capabilities.attenuate_for_child(),
            dev_origin: state.delegate.security.dev_origin.clone(),
            initial_url: child_initial_url,
            initial_file_dir: child_file_dir,
            files: RefCell::new(FileAccessRegistry::new()),
            directory_watches: RefCell::default(),
            document: lifecycle::DocumentLifetime::default(),
        },
        geometry: WindowGeometryState {
            default_title: title_owned,
            explicit_title: RefCell::new(None),
            last_observed_fullscreen: Cell::new(window.fullscreen().is_some()),
            consumed_f11: Cell::new(None),
            last_inner_size: Cell::new(window.inner_size()),
            min_size: MIN_SET_WINDOW_SIZE,
            max_size: MAX_SET_WINDOW_SIZE,
            window_visible: Cell::new(true),
            animating: Cell::new(false),
            has_painted: Cell::new(false),
            move_debounce: MoveDebounce::default(),
        },
        platform: PlatformIntegration {
            autostart_app_name: state.delegate.platform.autostart_app_name.clone(),
            autostart_args: state.delegate.platform.autostart_args.clone(),
            tray: state.delegate.platform.tray.clone(),
            presentations: false,
            tray_active: false,
            close_to_tray: false,
            dark_theme: Cell::new(dark),
        },
        input_ui: InputUiState {
            allow_reload_shortcuts: state.delegate.input_ui.allow_reload_shortcuts,
            primary_down: Cell::new(false),
            input_method: Cell::new(None),
            #[cfg(target_os = "windows")]
            tooltip: RefCell::new(None),
            #[cfg(target_os = "windows")]
            native_tooltips: state.delegate.input_ui.native_tooltips,
        },
        lifecycle: LifecycleState {
            allow_async_close: state.delegate.lifecycle.allow_async_close,
            close_in_progress: Cell::new(false),
            close_started_at: Cell::new(None),
            should_exit: Cell::new(false),
            exit_requested: Cell::new(false),
            reload_in_progress: Cell::new(false),
            reload_requested: Cell::new(false),
            hard_reload_requested: Cell::new(false),
            controller: Lifecycle::default(),
        },
        ipc: IpcBridgeState {
            pending_captures: RefCell::new(VecDeque::new()),
            capture_in_progress: Cell::new(false),
            pending_session_ops: RefCell::new(VecDeque::new()),
            pending_child_windows: RefCell::new(VecDeque::new()),
            pending_async_tasks: RefCell::new(VecDeque::new()),
            pending_async_bytes: AsyncByteBudget::default(),
            pending_page_events: RefCell::new(VecDeque::new()),
            async_workers: state.delegate.ipc.async_workers.clone(),
            cached_site_data_json: RefCell::new("[]".to_owned()),
            window_messages: state.delegate.ipc.window_messages.clone(),
            window_message_lifetime: Rc::new(()),
            window_message_primary: false,
        },
    });

    let scale = Scale::new(window.scale_factor() as f32);
    let child_webview = match pending {
        PendingChildWindow::FromBridge { url, .. } => {
            WebViewBuilder::new(&state.servo, child_rc.clone())
                .url(url)
                .hidpi_scale_factor(scale)
                .delegate(child_delegate.clone())
                .user_content_manager(child_ucm.clone())
                .build()
        }
        PendingChildWindow::FromServoRequest(request) => request
            .builder(child_rc.clone())
            .hidpi_scale_factor(scale)
            .delegate(child_delegate.clone())
            .user_content_manager(child_ucm.clone())
            .build(),
    };
    child_webview.notify_theme_change(if dark { Theme::Dark } else { Theme::Light });
    child_webview.set_focused(window.has_focus());

    state.child_windows.push(ChildWindowEntry {
        window_id,
        webview: child_webview,
        _user_content_manager: child_ucm,
        rendering_context: child_rc,
        delegate: child_delegate,
        mouse_position: DevicePoint::zero(),
        modifiers: ModifiersState::empty(),
        composing: false,
        file_drop: FileDropState::default(),
    });

    if let Some((origin_window, cid)) = origin_and_call_id {
        send_async_reply(
            &state.delegate.runtime.waker,
            origin_window,
            cid,
            true,
            "opened".to_owned(),
            false,
        );
    }
}

impl ApplicationHandler<HostEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() {
            return;
        }
        let config = self.config.take().expect("HostConfig already consumed");
        let handler = self.handler.take().expect("HostHandler already consumed");
        let background_polling = handler.wants_background_polling();
        let non_interactive = self.automation.is_some() || self.screenshot_job.is_some();

        let (min_size, max_size) = self.window_limits;

        let single_instance = if let Some(ref mutex_name) = config.single_instance_name {
            match SingleInstanceLock::acquire(mutex_name) {
                Ok(Some(lock)) => Some(lock),
                Ok(None) => {
                    let payload = platform_services::build_second_instance_json(
                        &config.raw_args,
                        config.initial_deep_link.as_deref(),
                    );
                    let forwarded = platform_services::forward_to_running_instance(
                        &config.instance_tag,
                        &payload,
                    );
                    if !forwarded {
                        self.startup_error = Some(format!(
                            "Failed to forward launch arguments to the running instance ({mutex_name})"
                        ));
                    }
                    event_loop.exit();
                    return;
                }
                Err(err) => {
                    self.startup_error =
                        Some(format!("Failed to acquire single-instance lock: {err}"));
                    event_loop.exit();
                    return;
                }
            }
        } else {
            None
        };

        #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
        let mut attributes = Window::default_attributes()
            .with_title(&config.title)
            .with_inner_size(LogicalSize::new(
                f64::from(config.window.initial_size.width),
                f64::from(config.window.initial_size.height),
            ))
            .with_decorations(config.window.decorations)
            .with_transparent(config.window.transparent)
            .with_window_level(if config.window.always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            })
            .with_visible(!config.window.start_hidden);
        if let Some(min_size) = config.window.min_size {
            attributes = attributes.with_min_inner_size(LogicalSize::new(
                f64::from(min_size.width),
                f64::from(min_size.height),
            ));
        }
        if let Some(max_size) = config.window.max_size {
            attributes = attributes.with_max_inner_size(LogicalSize::new(
                f64::from(max_size.width),
                f64::from(max_size.height),
            ));
        }
        #[cfg(target_os = "windows")]
        {
            attributes = attributes.with_skip_taskbar(config.window.skip_taskbar);
        }
        let window = match event_loop.create_window(attributes) {
            Ok(window) => Rc::new(window),
            Err(err) => {
                self.startup_error = Some(format!("Failed to create window: {err}"));
                event_loop.exit();
                return;
            }
        };
        if let Some(position) = config.window.initial_position
            && logical_rect_visible(&window, position, config.window.initial_size)
        {
            window.set_outer_position(LogicalPosition::new(position.x, position.y));
        }

        let initial_dark = platform_services::detect_system_dark_mode().unwrap_or(false);
        let hwnd = hwnd_of(&window);
        if !config.window.decorations {
            platform_services::apply_dwm_rounded_corners(hwnd);
        }
        platform_services::apply_dwm_dark_mode(hwnd, initial_dark);
        if let Some(opacity) = config.window.opacity
            && !non_interactive
            && let Err(err) = platform_services::set_window_opacity(hwnd, opacity)
        {
            eprintln!("[window] Skipped applying initial opacity: {err}");
        }

        let wants_os_monitor = !non_interactive
            && (config.window.enable_tray
                || config.window.global_hotkey.is_some()
                || cfg!(target_os = "windows")
                || cfg!(unix));
        let tray = if wants_os_monitor {
            let proxy = self.waker.0.clone();
            let tray_cfg = TrayConfig {
                tooltip: config.title.clone(),
                presentations: config.window.presentations,
                show_tray_icon: config.window.enable_tray,
                hotkey: config.window.global_hotkey,
                instance_window_tag: config.instance_tag.clone(),
            };
            match TrayHandle::start(tray_cfg, move |action| {
                // Event loop already closed while tray listener was shutting down.
                let _ = proxy.send_event(HostEvent::Tray(action));
            }) {
                Ok(handle) => Some(Rc::new(handle)),
                Err(err) => {
                    if config.window.enable_tray || config.window.global_hotkey.is_some() {
                        eprintln!(
                            "[tray] Skipped system tray / OS event monitor initialization: {err}"
                        );
                    }
                    None
                }
            }
        } else {
            None
        };
        let tray_active = tray.as_ref().is_some_and(|handle| handle.has_tray_icon());

        let rendering_context = (|| -> Result<_, String> {
            let display = event_loop.display_handle().map_err(|err| err.to_string())?;
            let handle = window.window_handle().map_err(|err| err.to_string())?;
            let context = WindowRenderingContext::new(display, handle, window.inner_size())
                .map_err(|err| format!("{err:?}"))?;
            context.make_current().map_err(|err| format!("{err:?}"))?;
            Ok(Rc::new(context))
        })();
        let rendering_context = match rendering_context {
            Ok(context) => context,
            Err(err) => {
                self.startup_error = Some(format!("Failed to initialize window rendering: {err}"));
                event_loop.exit();
                return;
            }
        };

        let transparent_mode = config.window.transparent;
        let devtools_addr = config.devtools_addr.filter(|_| !non_interactive);
        let devtools_enabled = devtools_addr.is_some();
        let mut prefs = Preferences::default();
        prefs.layout_css_backdrop_filter_enabled = config.backdrop_filter;
        if transparent_mode {
            prefs.shell_background_color_rgba = [0.0, 0.0, 0.0, 0.0];
        }
        if let Some(addr) = devtools_addr {
            prefs.devtools_server_enabled = true;
            prefs.devtools_server_listen_address = addr;
        }
        let mut servo_builder = ServoBuilder::default()
            .preferences(prefs)
            .event_loop_waker(Box::new(self.waker.clone()));
        // Milestone B + Stage 1: always register `dn://` with disk asset root
        // (if present), compiled-in embedded fallback, and CSP headers.
        {
            let mut registry = servo::protocol_handler::ProtocolRegistry::default();
            let csp = Some(crate::protocol::build_csp_header(config.allow_wasm_csp));
            if registry
                .register(
                    crate::protocol::SCHEME,
                    crate::dn_protocol::DnAssetHandler::new(
                        config.asset_root.clone(),
                        config.embedded_assets,
                        csp,
                    ),
                )
                .is_err()
            {
                eprintln!("Failed to register dn:// protocol handler");
            }
            servo_builder = servo_builder.protocol_registry(registry);
        }
        let servo = servo_builder.build();
        servo.set_delegate(Rc::new(HostServoDelegate {
            devtools_enabled,
            hwnd,
        }));
        servo.setup_logging();

        // Bind each eligible page's frozen `window.Draconium` to this launch's session token.
        let session_token = match bridge::generate_session_token() {
            Ok(token) => token,
            Err(err) => {
                self.startup_error = Some(err.to_owned());
                event_loop.exit();
                return;
            }
        };
        let user_content_manager = Rc::new(UserContentManager::new(&servo));
        if transparent_mode {
            user_content_manager.add_stylesheet(Rc::new(UserStyleSheet::new(
                "html, body { background: transparent !important; background-image: none !important; }"
                    .to_owned(),
                Url::parse("dn://app/dn-transparent.css").expect("valid static stylesheet URL"),
            )));
        }
        user_content_manager.add_script(Rc::new(UserScript::new(
            bridge::render_preload_script_for_origin(&session_token, config.url.as_str()),
            None,
        )));

        let initial_page_events = config
            .initial_deep_link
            .into_iter()
            .map(|uri| PageEvent {
                name: Cow::Borrowed("deep-link"),
                json: crate::json::json_string(&uri),
            })
            .collect();

        let initial_url = config.url.clone();
        let initial_file_dir = bridge::resolve_initial_file_dir(initial_url.as_str());
        let move_debounce = MoveDebounce::default();
        move_debounce.suppress_for_grace(Instant::now());
        let delegate = Rc::new(Delegate {
            runtime: HostRuntime {
                window,
                waker: self.waker.clone(),
                handler: Rc::new(RefCell::new(handler)),
                crash_dir: config.crash_dir,
                non_interactive,
            },
            security: SecurityContext {
                session_token,
                capabilities: config.capabilities,
                dev_origin: config.dev_origin,
                initial_url,
                initial_file_dir,
                files: RefCell::new(FileAccessRegistry::new()),
                directory_watches: RefCell::default(),
                document: lifecycle::DocumentLifetime::default(),
            },
            geometry: WindowGeometryState {
                default_title: config.title,
                explicit_title: RefCell::new(None),
                last_observed_fullscreen: Cell::new(false),
                consumed_f11: Cell::new(None),
                last_inner_size: Cell::new(PhysicalSize::new(0, 0)),
                min_size,
                max_size,
                window_visible: Cell::new(!config.window.start_hidden),
                animating: Cell::new(false),
                has_painted: Cell::new(false),
                move_debounce,
            },
            platform: PlatformIntegration {
                autostart_app_name: config.autostart_app_name,
                autostart_args: config.autostart_args,
                tray: tray.clone(),
                presentations: config.window.presentations,
                tray_active,
                close_to_tray: config.window.close_to_tray && tray_active,
                dark_theme: Cell::new(initial_dark),
            },
            input_ui: InputUiState {
                allow_reload_shortcuts: config.allow_reload_shortcuts,
                primary_down: Cell::new(false),
                input_method: Cell::new(None),
                #[cfg(target_os = "windows")]
                tooltip: RefCell::new(None),
                #[cfg(target_os = "windows")]
                native_tooltips: config.native_tooltips,
            },
            lifecycle: LifecycleState {
                allow_async_close: config.allow_async_close,
                close_in_progress: Cell::new(false),
                close_started_at: Cell::new(None),
                should_exit: Cell::new(false),
                exit_requested: Cell::new(false),
                reload_in_progress: Cell::new(false),
                reload_requested: Cell::new(false),
                hard_reload_requested: Cell::new(false),
                controller: Lifecycle::default(),
            },
            ipc: IpcBridgeState {
                pending_captures: RefCell::new(VecDeque::new()),
                capture_in_progress: Cell::new(false),
                pending_session_ops: RefCell::new(VecDeque::new()),
                pending_child_windows: RefCell::new(VecDeque::new()),
                pending_async_tasks: RefCell::new(VecDeque::new()),
                pending_async_bytes: AsyncByteBudget::default(),
                pending_page_events: RefCell::new(initial_page_events),
                async_workers: AsyncWorkers::default(),
                cached_site_data_json: RefCell::new("[]".to_owned()),
                window_messages: Rc::new(RefCell::new(window_messaging::Broker::new())),
                window_message_lifetime: Rc::new(()),
                window_message_primary: true,
            },
        });
        delegate
            .geometry
            .last_observed_fullscreen
            .set(delegate.runtime.window.fullscreen().is_some());
        delegate
            .geometry
            .last_inner_size
            .set(delegate.runtime.window.inner_size());
        let webview = WebViewBuilder::new(&servo, rendering_context.clone())
            .url(config.url)
            .hidpi_scale_factor(Scale::new(delegate.runtime.window.scale_factor() as f32))
            .delegate(delegate.clone())
            .user_content_manager(user_content_manager.clone())
            .build();
        webview.notify_theme_change(if initial_dark {
            Theme::Dark
        } else {
            Theme::Light
        });
        webview.set_focused(delegate.runtime.window.has_focus());
        self.state = Some(State {
            webview,
            child_windows: Vec::new(),
            _user_content_manager: user_content_manager,
            servo,
            rendering_context,
            delegate,
            _single_instance: single_instance,
            _tray: tray,
            background_polling,
            next_bg_poll: Instant::now() + BACKGROUND_POLL_INTERVAL,
            needs_spin: false,
            mouse_position: DevicePoint::zero(),
            modifiers: ModifiersState::empty(),
            composing: false,
            file_drop: FileDropState::default(),
        });
        self.state.as_ref().unwrap().servo.spin_event_loop();
    }

    fn user_event(&mut self, _: &ActiveEventLoop, event: HostEvent) {
        let Some(state) = &self.state else {
            return;
        };
        match event {
            HostEvent::Wake => {}
            HostEvent::AsyncIpcReply {
                target_window,
                call_id,
                ok,
                payload,
                is_json,
            } => {
                if let Some((delegate, webview)) = target_delegate_and_webview(state, target_window)
                {
                    deliver_async_reply(delegate, webview, call_id, ok, &payload, is_json);
                }
            }
            HostEvent::CaptureFinished {
                target_window,
                call_id,
                event_json,
                reply_result,
            } => {
                if let Some((delegate, webview)) = target_delegate_and_webview(state, target_window)
                {
                    delegate.ipc.capture_in_progress.set(false);
                    delegate.dispatch_page_event(webview, "capture-saved", &event_json);
                    if let Some(cid) = call_id {
                        let (ok, msg) = match reply_result {
                            Ok(name) => (true, name),
                            Err(err) => (false, err),
                        };
                        deliver_async_reply(delegate, webview, cid, ok, &msg, false);
                    }
                }
            }
            HostEvent::Tray(action) => match action {
                TrayAction::ToggleVisible => {
                    let next = !state.delegate.geometry.window_visible.get();
                    state.delegate.set_window_visible(next);
                }
                TrayAction::ShowChips => {
                    state.delegate.set_window_visible(true);
                    if let Err(err) = state
                        .delegate
                        .apply_presentation(&state.webview, Presentation::Chips)
                    {
                        eprintln!("[tray] Failed to switch to chips presentation: {err}");
                    }
                }
                TrayAction::ShowFlyout => {
                    state.delegate.set_window_visible(true);
                    if let Err(err) = state
                        .delegate
                        .apply_presentation(&state.webview, Presentation::Flyout)
                    {
                        eprintln!("[tray] Failed to switch to flyout presentation: {err}");
                    }
                }
                TrayAction::Quit => {
                    request_close(&state.webview, &state.delegate);
                }
                TrayAction::GlobalHotkey => {
                    let next = !state.delegate.geometry.window_visible.get();
                    state.delegate.set_window_visible(next);
                    state.delegate.dispatch_when_loaded(
                        &state.webview,
                        "global-hotkey",
                        crate::json::json_string("triggered"),
                    );
                }
                TrayAction::ThemeChanged(dark) => {
                    if let Some(dark) = dark.or_else(platform_services::detect_system_dark_mode)
                        && dark != state.delegate.platform.dark_theme.get()
                    {
                        let theme = if dark { Theme::Dark } else { Theme::Light };
                        let theme_json = if dark { "\"dark\"" } else { "\"light\"" };
                        let update = |delegate: &Delegate, webview: &WebView| {
                            delegate.platform.dark_theme.set(dark);
                            platform_services::apply_dwm_dark_mode(
                                hwnd_of(&delegate.runtime.window),
                                dark,
                            );
                            webview.notify_theme_change(theme);
                            delegate.dispatch_when_loaded(
                                webview,
                                "theme-changed",
                                theme_json.to_owned(),
                            );
                        };
                        update(&state.delegate, &state.webview);
                        for child in &state.child_windows {
                            update(&child.delegate, &child.webview);
                        }
                    }
                }
                TrayAction::PowerEvent(kind) => {
                    state.delegate.dispatch_when_loaded(
                        &state.webview,
                        "power-event",
                        crate::json::json_string(kind),
                    );
                }
                TrayAction::NotificationClicked => {
                    state.delegate.set_window_visible(true);
                    state.delegate.dispatch_when_loaded(
                        &state.webview,
                        "notification-clicked",
                        "{}".to_owned(),
                    );
                }
                TrayAction::SecondInstance(payload_json) => {
                    state.delegate.set_window_visible(true);
                    if let Some(uri) = crate::json::json_get_string(&payload_json, "deepLink")
                        && !uri.is_empty()
                    {
                        state.delegate.dispatch_when_loaded(
                            &state.webview,
                            "deep-link",
                            crate::json::json_string(&uri),
                        );
                    }
                    state.delegate.dispatch_when_loaded(
                        &state.webview,
                        "second-instance",
                        payload_json,
                    );
                }
            },
        }
        state.servo.spin_event_loop();
    }

    fn new_events(&mut self, _: &ActiveEventLoop, cause: StartCause) {
        if let Some(state) = &self.state
            && matches!(cause, StartCause::ResumeTimeReached { .. })
            && (state.delegate.geometry.animating.get()
                || state
                    .child_windows
                    .iter()
                    .any(|c| c.delegate.geometry.animating.get()))
        {
            state.servo.spin_event_loop();
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let (Some(automation), Some(state)) = (&mut self.automation, &mut self.state) {
            let mut ctx = AutomationContext {
                webview: &state.webview,
                servo: &state.servo,
                delegate: &state.delegate,
                mouse_position: &mut state.mouse_position,
                eval_result: &self.automation_eval,
                eval_pending: &mut self.automation_eval_pending,
                wake_until: &mut self.automation_wake_until,
            };
            automation.tick(&mut ctx);
        }
        if let (Some(job), Some(state)) = (&mut self.screenshot_job, &mut self.state) {
            job.advance(state);
        }
        if let Some(state) = &mut self.state
            && state.needs_spin
        {
            state.needs_spin = false;
            state.servo.spin_event_loop();
        }
        if let Some(state) = &mut self.state {
            let mut dispatched = state.delegate.flush_page_events(&state.webview);
            dispatched |= state.file_drop.flush(&state.delegate, &state.webview);
            for child in &mut state.child_windows {
                dispatched |= child.delegate.flush_page_events(&child.webview);
                dispatched |= child.file_drop.flush(&child.delegate, &child.webview);
            }
            if dispatched {
                state.servo.spin_event_loop();
            }
        }
        // Interactive PNG or PDF capture queued by `Draconium.window.{capturePng,exportPdf}` or `window.print()`.
        // Session & storage management operations (`SiteDataManager` / `NetworkManager`).
        if let Some(state) = &self.state {
            let has_capture_or_session = !state.delegate.ipc.pending_captures.borrow().is_empty()
                || !state.delegate.ipc.pending_session_ops.borrow().is_empty()
                || state.child_windows.iter().any(|c| {
                    !c.delegate.ipc.pending_captures.borrow().is_empty()
                        || !c.delegate.ipc.pending_session_ops.borrow().is_empty()
                });
            if has_capture_or_session {
                let mut targets: Vec<(Rc<Delegate>, WebView)> =
                    Vec::with_capacity(1 + state.child_windows.len());
                targets.push((state.delegate.clone(), state.webview.clone()));
                for child in &state.child_windows {
                    targets.push((child.delegate.clone(), child.webview.clone()));
                }
                let mut ran_capture = false;
                for (delegate, webview) in &targets {
                    if delegate.ipc.capture_in_progress.get() {
                        continue;
                    }
                    let pending = delegate.ipc.pending_captures.borrow_mut().pop_front();
                    if let Some(pending) = pending {
                        ran_capture |= start_capture(delegate, webview, pending);
                    }
                }
                if ran_capture {
                    state.servo.spin_event_loop();
                }

                let mut ran_session_op = false;
                for (delegate, _) in &targets {
                    let target_window = delegate.runtime.window.id();
                    while let Some(op) = delegate.ipc.pending_session_ops.borrow_mut().pop_front() {
                        ran_session_op = true;
                        match op {
                            PendingSessionOp::ListSiteData { call_id } => {
                                let entries = state
                                    .servo
                                    .site_data_manager()
                                    .site_data(StorageType::all());
                                let json = format_site_data_json(&entries);
                                *delegate.ipc.cached_site_data_json.borrow_mut() = json.clone();
                                if let Some(cid) = call_id {
                                    send_async_reply(
                                        &delegate.runtime.waker,
                                        target_window,
                                        cid,
                                        true,
                                        json,
                                        true,
                                    );
                                }
                            }
                            PendingSessionOp::ClearSiteData { call_id } => {
                                let entries = state
                                    .servo
                                    .site_data_manager()
                                    .site_data(StorageType::all());
                                let names: Vec<String> = entries.iter().map(|e| e.name()).collect();
                                let name_refs: Vec<&str> =
                                    names.iter().map(String::as_str).collect();
                                state
                                    .servo
                                    .site_data_manager()
                                    .clear_site_data(&name_refs, StorageType::all());
                                *delegate.ipc.cached_site_data_json.borrow_mut() = "[]".to_owned();
                                if let Some(cid) = call_id {
                                    send_async_reply(
                                        &delegate.runtime.waker,
                                        target_window,
                                        cid,
                                        true,
                                        "cleared".to_owned(),
                                        false,
                                    );
                                }
                            }
                            PendingSessionOp::ClearCookies {
                                session_only,
                                call_id,
                            } => {
                                if session_only {
                                    state.servo.site_data_manager().clear_session_cookies(None);
                                } else {
                                    state.servo.site_data_manager().clear_cookies(None);
                                }
                                if let Some(cid) = call_id {
                                    send_async_reply(
                                        &delegate.runtime.waker,
                                        target_window,
                                        cid,
                                        true,
                                        "cleared".to_owned(),
                                        false,
                                    );
                                }
                            }
                            PendingSessionOp::ClearCache { call_id } => {
                                state.servo.network_manager().clear_cache();
                                if let Some(cid) = call_id {
                                    send_async_reply(
                                        &delegate.runtime.waker,
                                        target_window,
                                        cid,
                                        true,
                                        "cleared".to_owned(),
                                        false,
                                    );
                                }
                            }
                        }
                    }
                }
                if ran_session_op {
                    state.servo.spin_event_loop();
                }
            }
        }
        // Keep the set of WebViews fixed while an asynchronous quit is in flight.
        // On cancellation the queued openings can proceed normally.
        if let Some(state) = &mut self.state
            && !async_quit_pending(&state.delegate)
        {
            let mut spawned = false;
            loop {
                let next_req = state
                    .delegate
                    .ipc
                    .pending_child_windows
                    .borrow_mut()
                    .pop_front();
                let Some(req) = next_req else {
                    break;
                };
                spawn_child_window(event_loop, state, req);
                spawned = true;
            }
            if spawned {
                if let Err(err) = state.rendering_context.make_current() {
                    eprintln!("[render] Failed to activate rendering context: {err:?}");
                }
                state.servo.spin_event_loop();
            }
        }
        // Execute queued non-blocking async IPC tasks (`Draconium.invokeAsync` and `*Async`).
        if let Some(state) = &self.state {
            let has_async = !state.delegate.ipc.pending_async_tasks.borrow().is_empty()
                || state
                    .child_windows
                    .iter()
                    .any(|c| !c.delegate.ipc.pending_async_tasks.borrow().is_empty());
            if has_async {
                let mut targets: Vec<(Rc<Delegate>, WebView)> =
                    Vec::with_capacity(1 + state.child_windows.len());
                targets.push((state.delegate.clone(), state.webview.clone()));
                for child in &state.child_windows {
                    targets.push((child.delegate.clone(), child.webview.clone()));
                }
                let mut ran_async = false;
                for (delegate, webview) in &targets {
                    let tasks = std::mem::take(&mut *delegate.ipc.pending_async_tasks.borrow_mut());
                    delegate.ipc.pending_async_bytes.clear();
                    let document = delegate.security.document.lease();
                    for task in tasks {
                        if !document.is_current()
                            || delegate.lifecycle.should_exit.get()
                            || !delegate.is_active_page_origin(webview)
                        {
                            break;
                        }
                        ran_async = true;
                        match task {
                            PendingAsyncTask::App {
                                call_id,
                                command,
                                payload,
                            } => {
                                let res = delegate
                                    .runtime
                                    .handler
                                    .borrow_mut()
                                    .handle_request(&command, &payload);
                                let (ok, out) = match res {
                                    Ok(s) => (true, s),
                                    Err(e) => (false, e),
                                };
                                deliver_async_reply(delegate, webview, call_id, ok, &out, false);
                            }
                            PendingAsyncTask::Window {
                                call_id,
                                command,
                                payload,
                                parse_json,
                            } => {
                                let res = delegate.handle_window_command(
                                    command,
                                    &payload,
                                    Some(call_id),
                                    webview,
                                );
                                let (ok, out) = match res {
                                    Ok(s) => (true, s),
                                    Err(e) => (false, e),
                                };
                                deliver_async_reply(
                                    delegate, webview, call_id, ok, &out, parse_json,
                                );
                            }
                        }
                    }
                }
                if ran_async {
                    state.servo.spin_event_loop();
                }
            }
        }
        if let Some(state) = &self.state
            && dispatch_window_messages(state)
        {
            state.servo.spin_event_loop();
        }
        // Background push events (e.g. host file watchers or periodic feeds).
        if let Some(state) = &mut self.state
            && state.background_polling
            && state.webview.load_status() == LoadStatus::Complete
            && !state.delegate.lifecycle.should_exit.get()
            && Instant::now() >= state.next_bg_poll
        {
            state.next_bg_poll = Instant::now() + BACKGROUND_POLL_INTERVAL;
            let pushed = state
                .delegate
                .runtime
                .handler
                .borrow_mut()
                .poll_background_event();
            if let Some((event_name, json_payload)) = pushed {
                state.webview.evaluate_javascript(
                    bridge::dispatch_script(event_name.as_ref(), &json_payload),
                    |_| {},
                );
                state.servo.spin_event_loop();
            }
        }
        // A page-issued `dn-window:close` runs the same close flow as the
        // window's close button (including the before-close hook).
        if let Some(state) = &self.state {
            if state.delegate.lifecycle.allow_async_close {
                handle_async_lifecycle(state);
            } else {
                if state.delegate.lifecycle.exit_requested.get()
                    && !state.delegate.lifecycle.close_in_progress.get()
                {
                    state.delegate.lifecycle.exit_requested.set(false);
                    request_close(&state.webview, &state.delegate);
                }
                // Process bridge and keyboard reloads for the originating WebView.
                handle_reload_requests(&state.webview, &state.delegate, &state.servo);
                for child in &state.child_windows {
                    handle_reload_requests(&child.webview, &child.delegate, &state.servo);
                }
            }
        }
        // Reap any child windows that requested close or received `notify_closed`.
        if let Some(state) = &mut self.state
            && !state.child_windows.is_empty()
        {
            state.child_windows.retain(|child| {
                let exiting = child.delegate.lifecycle.should_exit.get()
                    || child.delegate.lifecycle.exit_requested.get();
                if exiting {
                    child.delegate.revoke_document_access();
                }
                !exiting
            });
        }
        // Save the window position once a move burst settles.
        if let Some(state) = &self.state {
            state.delegate.flush_pending_move(false);
        }
        // Drive Servo while waiting for the JS before-close hook. A timeout needs
        // an explicit user decision before discarding any unsaved changes.
        if let Some(state) = &self.state
            && state.delegate.lifecycle.close_in_progress.get()
        {
            state.servo.spin_event_loop();
            if !state.delegate.lifecycle.should_exit.get()
                && state
                    .delegate
                    .lifecycle
                    .close_started_at
                    .get()
                    .is_some_and(|started| close_timed_out(started, Instant::now()))
            {
                state.delegate.lifecycle.close_in_progress.set(false);
                state.delegate.lifecycle.close_started_at.set(None);
                if embedder_ui::show_confirm(
                    hwnd_of(&state.delegate.runtime.window),
                    &state.delegate.geometry.default_title,
                    "The page did not respond to the close request. Close anyway?",
                    state.delegate.runtime.non_interactive,
                ) {
                    state.delegate.lifecycle.should_exit.set(true);
                }
            }
        }
        if self
            .state
            .as_ref()
            .is_some_and(|state| state.delegate.lifecycle.should_exit.get())
        {
            if let Some(state) = &self.state {
                state.delegate.revoke_document_access();
                for child in &state.child_windows {
                    child.delegate.revoke_document_access();
                }
            }
            if let (Some(automation), Some(state)) = (&mut self.automation, &mut self.state) {
                let mut ctx = AutomationContext {
                    webview: &state.webview,
                    servo: &state.servo,
                    delegate: &state.delegate,
                    mouse_position: &mut state.mouse_position,
                    eval_result: &self.automation_eval,
                    eval_pending: &mut self.automation_eval_pending,
                    wake_until: &mut self.automation_wake_until,
                };
                automation.tick(&mut ctx);
            }
            event_loop.exit();
            return;
        }
        let animating = self.state.as_ref().is_some_and(|state| {
            state.delegate.geometry.animating.get()
                || state
                    .child_windows
                    .iter()
                    .any(|c| c.delegate.geometry.animating.get())
        });
        let mut deadline = if animating {
            Some(Instant::now() + Duration::from_millis(16))
        } else {
            None
        };
        if let Some(state) = &self.state
            && state.background_polling
            && state.webview.load_status() == LoadStatus::Complete
        {
            deadline = Some(deadline.map_or(state.next_bg_poll, |d| d.min(state.next_bg_poll)));
        }
        // Wake up when a pending move position becomes due to save, even if
        // nothing else stirs the event loop after the drag ends.
        if let Some(state) = &self.state
            && let Some(due) = state.delegate.geometry.move_debounce.next_due()
        {
            deadline = Some(deadline.map_or(due, |d| d.min(due)));
        }
        if let Some(state) = &self.state
            && (state.delegate.lifecycle.close_in_progress.get()
                || state.delegate.lifecycle.controller.current().is_some()
                || state
                    .child_windows
                    .iter()
                    .any(|child| child.delegate.lifecycle.controller.current().is_some()))
        {
            let now = Instant::now();
            let close_wake = if state.delegate.lifecycle.allow_async_close {
                now + lifecycle::POLL_INTERVAL
            } else {
                close_poll_deadline(now)
            };
            deadline = Some(deadline.map_or(close_wake, |d| d.min(close_wake)));
        }
        if self.automation.is_some() {
            let auto_wake = self
                .automation_wake_until
                .take()
                .unwrap_or_else(|| Instant::now() + Duration::from_millis(25));
            deadline = Some(deadline.map_or(auto_wake, |d| d.min(auto_wake)));
        }
        if let Some(job) = &self.screenshot_job {
            let shot_wake = job
                .wait_until
                .unwrap_or_else(|| Instant::now() + Duration::from_millis(25));
            deadline = Some(deadline.map_or(shot_wake, |d| d.min(shot_wake)));
        }
        event_loop.set_control_flow(match deadline {
            Some(instant) => ControlFlow::WaitUntil(instant),
            None => ControlFlow::Wait,
        });
    }

    fn window_event(&mut self, _: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        let Some(state) = &mut self.state else {
            return;
        };
        if window_id != state.delegate.runtime.window.id() {
            if let Some(idx) = state
                .child_windows
                .iter()
                .position(|c| c.window_id == window_id)
            {
                if clears_tooltip(&event) {
                    state.child_windows[idx].delegate.dismiss_native_tooltip();
                }
                let mut spin_now = true;
                match event {
                    WindowEvent::CloseRequested => {
                        let child = &state.child_windows[idx];
                        if child.delegate.lifecycle.allow_async_close {
                            request_close(&child.webview, &child.delegate);
                        } else {
                            child.delegate.revoke_document_access();
                            state.child_windows.remove(idx);
                        }
                    }
                    WindowEvent::RedrawRequested => {
                        let child = &state.child_windows[idx];
                        if let Err(err) = child.rendering_context.make_current() {
                            eprintln!("[render] Failed to activate child window context: {err:?}");
                        }
                        child
                            .delegate
                            .paint_frame(&child.webview, &child.rendering_context);
                        spin_now = false;
                    }
                    WindowEvent::Resized(size) => {
                        let child = &state.child_windows[idx];
                        if !child.delegate.resize_viewport(
                            &child.webview,
                            &child.rendering_context,
                            &state.servo,
                            size,
                        ) {
                            return;
                        }
                        child
                            .delegate
                            .paint_frame(&child.webview, &child.rendering_context);
                        spin_now = false;
                    }
                    WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                        let child = &state.child_windows[idx];
                        child
                            .webview
                            .set_hidpi_scale_factor(Scale::new(scale_factor as f32));
                        let size = child.delegate.runtime.window.inner_size();
                        child.delegate.geometry.last_inner_size.set(size);
                        child.webview.resize(size);
                    }
                    WindowEvent::Focused(focused) => {
                        let child = &mut state.child_windows[idx];
                        child.webview.set_focused(focused);
                        if !focused {
                            child.modifiers = ModifiersState::empty();
                            child.composing = false;
                            child.delegate.input_ui.primary_down.set(false);
                        }
                    }
                    WindowEvent::CursorMoved { position, .. } => {
                        let child = &mut state.child_windows[idx];
                        child.mouse_position =
                            DevicePoint::new(position.x as f32, position.y as f32);
                        child.webview.notify_input_event(InputEvent::MouseMove(
                            MouseMoveEvent::new(child.mouse_position.into()),
                        ));
                        state.needs_spin = true;
                        spin_now = false;
                    }
                    WindowEvent::CursorLeft { .. } => {
                        let child = &state.child_windows[idx];
                        child
                            .webview
                            .notify_input_event(InputEvent::MouseLeftViewport(
                                MouseLeftViewportEvent::default(),
                            ));
                    }
                    WindowEvent::MouseInput {
                        state: key, button, ..
                    } => {
                        let child = &state.child_windows[idx];
                        if button == winit::event::MouseButton::Left {
                            child
                                .delegate
                                .input_ui
                                .primary_down
                                .set(key == ElementState::Pressed);
                        }
                        let action = match key {
                            ElementState::Pressed => MouseButtonAction::Down,
                            ElementState::Released => MouseButtonAction::Up,
                        };
                        child.webview.notify_input_event(InputEvent::MouseButton(
                            MouseButtonEvent::new(
                                action,
                                input::mouse_button(button),
                                child.mouse_position.into(),
                            ),
                        ));
                    }
                    WindowEvent::MouseWheel { delta, .. } => {
                        let child = &state.child_windows[idx];
                        let (x, y, mode) = match delta {
                            MouseScrollDelta::LineDelta(x, y) => {
                                (f64::from(x), f64::from(y), WheelMode::DeltaLine)
                            }
                            MouseScrollDelta::PixelDelta(delta) => {
                                (delta.x, delta.y, WheelMode::DeltaPixel)
                            }
                        };
                        child
                            .webview
                            .notify_input_event(InputEvent::Wheel(WheelEvent::new(
                                WheelDelta { x, y, z: 0.0, mode },
                                child.mouse_position.into(),
                                input::keyboard_modifiers(child.modifiers),
                            )));
                    }
                    WindowEvent::ModifiersChanged(modifiers) => {
                        state.child_windows[idx].modifiers = modifiers.state();
                        spin_now = false;
                    }
                    WindowEvent::KeyboardInput {
                        event,
                        is_synthetic,
                        ..
                    } => {
                        let child = &state.child_windows[idx];
                        handle_keyboard_input(
                            &child.webview,
                            &child.delegate,
                            &event,
                            child.modifiers,
                            child.composing,
                            is_synthetic,
                        );
                    }
                    WindowEvent::Ime(ime) => {
                        let child = &mut state.child_windows[idx];
                        let composition = match ime {
                            Ime::Enabled => {
                                child.composing = true;
                                Some((CompositionState::Start, String::new()))
                            }
                            Ime::Preedit(text, _) => {
                                child.composing = true;
                                Some((CompositionState::Update, text))
                            }
                            Ime::Commit(text) => {
                                child.composing = false;
                                child.webview.notify_input_event(InputEvent::Ime(
                                    ImeEvent::Composition(CompositionEvent {
                                        state: CompositionState::Update,
                                        data: text.clone(),
                                    }),
                                ));
                                Some((CompositionState::End, text))
                            }
                            Ime::Disabled => {
                                child.composing = false;
                                None
                            }
                        };
                        if let Some((cstate, data)) = composition {
                            child.webview.notify_input_event(InputEvent::Ime(
                                ImeEvent::Composition(CompositionEvent {
                                    state: cstate,
                                    data,
                                }),
                            ));
                        }
                    }
                    WindowEvent::HoveredFile(_) => {
                        let child = &mut state.child_windows[idx];
                        child.file_drop.hover(&child.delegate, &child.webview);
                    }
                    WindowEvent::HoveredFileCancelled => {
                        let child = &mut state.child_windows[idx];
                        child.file_drop.cancel(&child.delegate, &child.webview);
                    }
                    WindowEvent::DroppedFile(path) => {
                        let child = &mut state.child_windows[idx];
                        child.file_drop.drop_file(&child.delegate, path);
                    }
                    _ => {
                        spin_now = false;
                    }
                }
                if spin_now {
                    state.servo.spin_event_loop();
                }
            }
            return;
        }
        if clears_tooltip(&event) {
            state.delegate.dismiss_native_tooltip();
        }
        let mut spin_now = true;
        let webview = &state.webview;
        match event {
            WindowEvent::CloseRequested => {
                if state.delegate.platform.close_to_tray {
                    state.delegate.set_window_visible(false);
                } else {
                    request_close(webview, &state.delegate);
                }
            }
            WindowEvent::RedrawRequested => {
                if let Err(err) = state.rendering_context.make_current() {
                    eprintln!("[render] Failed to activate rendering context: {err:?}");
                }
                state
                    .delegate
                    .paint_frame(webview, &state.rendering_context);
                spin_now = false;
            }
            WindowEvent::Resized(size) => {
                if !state.delegate.resize_viewport(
                    webview,
                    &state.rendering_context,
                    &state.servo,
                    size,
                ) {
                    return;
                }
                state
                    .delegate
                    .paint_frame(webview, &state.rendering_context);
                spin_now = false;
            }
            WindowEvent::Moved(position) => {
                // Position persistence (Milestone A): ignore OS minimize
                // sentinel coordinates (e.g. Windows `-32000, -32000`),
                // off-screen moves, and programmatic placement bursts.
                if state.delegate.runtime.window.is_minimized() == Some(true) {
                    return;
                }
                if state
                    .delegate
                    .geometry
                    .move_debounce
                    .is_suppressed(Instant::now())
                {
                    return;
                }
                let size = state.delegate.runtime.window.outer_size();
                if !physical_rect_visible(
                    &state.delegate.runtime.window,
                    position.x,
                    position.y,
                    size.width,
                    size.height,
                ) {
                    return;
                }
                let logical = window_state::physical_to_logical_position(
                    position.x,
                    position.y,
                    state.delegate.runtime.window.scale_factor(),
                );
                state
                    .delegate
                    .geometry
                    .move_debounce
                    .record((logical.x, logical.y), Instant::now());
                spin_now = false;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                webview.set_hidpi_scale_factor(Scale::new(scale_factor as f32));
                let size = state.delegate.runtime.window.inner_size();
                state.delegate.geometry.last_inner_size.set(size);
                webview.resize(size);
            }
            WindowEvent::Focused(focused) => {
                webview.set_focused(focused);
                if !focused {
                    state.modifiers = ModifiersState::empty();
                    state.composing = false;
                    state.delegate.input_ui.primary_down.set(false);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                state.mouse_position = DevicePoint::new(position.x as f32, position.y as f32);
                webview.notify_input_event(InputEvent::MouseMove(MouseMoveEvent::new(
                    state.mouse_position.into(),
                )));
                state.needs_spin = true;
                spin_now = false;
            }
            WindowEvent::CursorLeft { .. } => {
                webview.notify_input_event(InputEvent::MouseLeftViewport(
                    MouseLeftViewportEvent::default(),
                ));
            }
            WindowEvent::MouseInput {
                state: key, button, ..
            } => {
                if button == winit::event::MouseButton::Left {
                    state
                        .delegate
                        .input_ui
                        .primary_down
                        .set(key == ElementState::Pressed);
                }
                let action = match key {
                    ElementState::Pressed => MouseButtonAction::Down,
                    ElementState::Released => MouseButtonAction::Up,
                };
                webview.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(
                    action,
                    input::mouse_button(button),
                    state.mouse_position.into(),
                )));
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // Keep discrete line input separate from a trackpad's pixel input.
                let (x, y, mode) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        (f64::from(x), f64::from(y), WheelMode::DeltaLine)
                    }
                    MouseScrollDelta::PixelDelta(delta) => {
                        (delta.x, delta.y, WheelMode::DeltaPixel)
                    }
                };
                webview.notify_input_event(InputEvent::Wheel(WheelEvent::new(
                    WheelDelta { x, y, z: 0.0, mode },
                    state.mouse_position.into(),
                    input::keyboard_modifiers(state.modifiers),
                )));
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                state.modifiers = modifiers.state();
                spin_now = false;
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                handle_keyboard_input(
                    webview,
                    &state.delegate,
                    &event,
                    state.modifiers,
                    state.composing,
                    is_synthetic,
                );
            }
            WindowEvent::Ime(ime) => {
                let composition = match ime {
                    Ime::Enabled => {
                        state.composing = true;
                        Some((CompositionState::Start, String::new()))
                    }
                    Ime::Preedit(text, _) => {
                        state.composing = true;
                        Some((CompositionState::Update, text))
                    }
                    Ime::Commit(text) => {
                        state.composing = false;
                        webview.notify_input_event(InputEvent::Ime(ImeEvent::Composition(
                            CompositionEvent {
                                state: CompositionState::Update,
                                data: text.clone(),
                            },
                        )));
                        Some((CompositionState::End, text))
                    }
                    Ime::Disabled => {
                        state.composing = false;
                        // On Windows this also follows a normal composition commit.
                        // It must not dismiss the editor or clear its focus.
                        None
                    }
                };
                if let Some((state, data)) = composition {
                    webview.notify_input_event(InputEvent::Ime(ImeEvent::Composition(
                        CompositionEvent { state, data },
                    )));
                }
            }
            WindowEvent::HoveredFile(_) => state.file_drop.hover(&state.delegate, webview),
            WindowEvent::HoveredFileCancelled => state.file_drop.cancel(&state.delegate, webview),
            WindowEvent::DroppedFile(path) => state.file_drop.drop_file(&state.delegate, path),
            _ => {
                spin_now = false;
            }
        }
        if spin_now {
            state.servo.spin_event_loop();
        }
    }
}

#[derive(Clone)]
struct Waker(EventLoopProxy<HostEvent>);

struct HostServoDelegate {
    devtools_enabled: bool,
    hwnd: isize,
}

impl ServoDelegate for HostServoDelegate {
    fn notify_devtools_server_started(&self, port: u16, _token: String) {
        eprintln!("[devtools] Firefox RDP server ready on loopback port {port}");
    }

    fn request_devtools_connection(&self, request: AllowOrDenyRequest) {
        // Servo checks its own token before invoking this callback. Require
        // local user consent for the standard (tokenless) Firefox connection.
        if self.devtools_enabled
            && embedder_ui::show_confirm(
                self.hwnd,
                "Firefox DevTools",
                "Allow this local connection to inspect and control the WebView?",
                false,
            )
        {
            request.allow();
        } else {
            request.deny();
        }
    }

    fn notify_error(&self, error: ServoError) {
        eprintln!("[servo error] {error:?}");
    }
}

#[derive(Debug)]
enum HostEvent {
    Wake,
    Tray(TrayAction),
    AsyncIpcReply {
        target_window: WindowId,
        call_id: AsyncCallId,
        ok: bool,
        payload: String,
        is_json: bool,
    },
    CaptureFinished {
        target_window: WindowId,
        call_id: Option<AsyncCallId>,
        event_json: String,
        reply_result: Result<String, String>,
    },
}

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        // Best-effort wake; the event loop may already have exited.
        let _ = self.0.send_event(HostEvent::Wake);
    }
}

/// Automated screenshot capture job (`--screenshot <path>`, Milestone C).
struct ScreenshotJob {
    path: PathBuf,
    started_at: Instant,
    wait_until: Option<Instant>,
    in_flight: bool,
    result: Rc<RefCell<Option<Result<String, String>>>>,
}

impl ScreenshotJob {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            started_at: Instant::now(),
            wait_until: None,
            in_flight: false,
            result: Rc::new(RefCell::new(None)),
        }
    }

    fn advance(&mut self, state: &State) {
        let now = Instant::now();
        if now.duration_since(self.started_at) > SCREENSHOT_TIMEOUT {
            eprintln!("SCREENSHOT_FAILED: timed out waiting for frame");
            std::process::exit(1);
        }
        if self.in_flight {
            if let Some(outcome) = self.result.borrow_mut().take() {
                match outcome {
                    Ok(summary) => {
                        println!("{summary}");
                        state.delegate.lifecycle.should_exit.set(true);
                    }
                    Err(err) => {
                        eprintln!("SCREENSHOT_FAILED: {err}");
                        std::process::exit(1);
                    }
                }
            }
            return;
        }
        if state.webview.load_status() != LoadStatus::Complete
            || !state.delegate.geometry.has_painted.get()
        {
            return;
        }
        match self.wait_until {
            None => {
                // Allow one brief settle window after initial paint so JS
                // startup state (e.g. initial IPC hydration) renders.
                self.wait_until = Some(now + Duration::from_millis(250));
                return;
            }
            Some(deadline) if now < deadline => return,
            Some(_) => {
                self.wait_until = None;
            }
        }
        self.in_flight = true;
        let path = self.path.clone();
        let slot = self.result.clone();
        let waker = state.delegate.runtime.waker.clone();
        state.webview.take_screenshot(None, move |capture| {
            let outcome = match capture {
                Ok(image) => {
                    let report =
                        embedder_ui::analyze_rgba_image(image.width(), image.height(), image.as_raw());
                    let dir_ready = match path.parent() {
                        Some(parent) if !parent.as_os_str().is_empty() => {
                            std::fs::create_dir_all(parent).map_err(|err| {
                                format!(
                                    "PNG directory creation failed ({}): {err}",
                                    parent.display()
                                )
                            })
                        }
                        _ => Ok(()),
                    };
                    match dir_ready {
                        Ok(()) => match image.save(&path) {
                            Ok(()) => Ok(format!(
                                "SCREENSHOT_OK width={} height={} sampled_pixels={} distinct_colors={} non_blank={} path={}",
                                report.width,
                                report.height,
                                report.sampled_pixels,
                                report.distinct_colors,
                                report.non_blank,
                                path.display()
                            )),
                            Err(err) => Err(format!("PNG save failed ({}): {err}", path.display())),
                        },
                        Err(err) => Err(err),
                    }
                }
                Err(err) => Err(format!("capture failed: {err:?}")),
            };
            *slot.borrow_mut() = Some(outcome);
            waker.wake();
        });
        state.servo.spin_event_loop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_window_limits_that_conflict_with_bridge_clamp() {
        let url = Url::parse("dn://app/index.html").unwrap();
        let window =
            WindowConfig::standard(180, 100).with_max_size(Some(HostLogicalSize::new(180, 100)));
        let native_only = HostConfig::new("Test", url).with_window(window);
        assert!(effective_window_limits(&native_only).is_ok());
        let with_bridge = native_only.with_capabilities(Capabilities::standard_desktop());
        assert!(effective_window_limits(&with_bridge).is_err());
    }

    #[test]
    fn worker_slots_are_bounded_and_reusable() {
        let workers = AsyncWorkers::default();
        let mut slots = (0..MAX_ASYNC_WORKERS)
            .map(|_| workers.try_reserve().unwrap())
            .collect::<Vec<_>>();
        assert!(workers.try_reserve().is_err());
        slots.pop();
        assert!(workers.try_reserve().is_ok());
    }

    #[test]
    fn full_request_queue_preserves_queued_requests() {
        let queue = RefCell::new(VecDeque::new());
        assert!(queue_request(&queue, 1, "first").is_ok());
        assert!(queue_request(&queue, 1, "second").is_err());
        assert_eq!(queue.into_inner().pop_front(), Some("first"));
    }

    #[test]
    fn host_config_reload_shortcuts_defaults_true_and_can_disable() {
        let url = Url::parse("dn://app/index.html").expect("valid URL");
        let default_cfg = HostConfig::new("App", url.clone());
        assert!(default_cfg.allow_reload_shortcuts);

        let disabled_cfg = HostConfig::new("App", url).with_reload_shortcuts(false);
        assert!(!disabled_cfg.allow_reload_shortcuts);
        assert!(
            disabled_cfg
                .with_reload_shortcuts(true)
                .allow_reload_shortcuts
        );
    }

    #[test]
    fn reload_shortcut_classification_respects_flag_modifiers_and_ime() {
        let f5 = WinitKey::Named(WinitNamedKey::F5);
        let r = WinitKey::Character("r".into());
        let upper_r = WinitKey::Character("R".into());
        let f2 = WinitKey::Named(WinitNamedKey::F2);

        assert_eq!(
            classify_reload_shortcut(true, false, ModifiersState::empty(), &f5),
            ReloadShortcut::Reload
        );
        assert_eq!(
            classify_reload_shortcut(true, false, ModifiersState::CONTROL, &r),
            ReloadShortcut::Reload
        );
        assert_eq!(
            classify_reload_shortcut(true, false, ModifiersState::CONTROL, &f5),
            ReloadShortcut::HardReload
        );
        assert_eq!(
            classify_reload_shortcut(
                true,
                false,
                ModifiersState::CONTROL | ModifiersState::SHIFT,
                &upper_r,
            ),
            ReloadShortcut::HardReload
        );
        assert_eq!(
            classify_reload_shortcut(true, false, ModifiersState::empty(), &f2),
            ReloadShortcut::None
        );
        assert_eq!(
            classify_reload_shortcut(true, true, ModifiersState::empty(), &f5),
            ReloadShortcut::None
        );
        assert_eq!(
            classify_reload_shortcut(true, false, ModifiersState::ALT, &f5),
            ReloadShortcut::None
        );
        assert_eq!(
            classify_reload_shortcut(true, false, ModifiersState::SUPER, &r),
            ReloadShortcut::None
        );

        assert_eq!(
            classify_reload_shortcut(false, false, ModifiersState::empty(), &f5),
            ReloadShortcut::None
        );
        assert_eq!(
            classify_reload_shortcut(false, false, ModifiersState::CONTROL, &r),
            ReloadShortcut::None
        );
        assert_eq!(
            classify_reload_shortcut(false, false, ModifiersState::CONTROL, &f5),
            ReloadShortcut::None
        );
        assert_eq!(
            classify_reload_shortcut(
                false,
                false,
                ModifiersState::CONTROL | ModifiersState::SHIFT,
                &r,
            ),
            ReloadShortcut::None
        );
    }

    #[test]
    fn close_timeout_and_poll_deadline_behave_as_configured() {
        let start = Instant::now();
        assert!(!close_timed_out(start, start));
        assert!(!close_timed_out(start, start + Duration::from_millis(500)));
        assert!(close_timed_out(start, start + Duration::from_millis(501)));
        assert_eq!(
            close_poll_deadline(start).duration_since(start),
            Duration::from_millis(25)
        );
    }
}
