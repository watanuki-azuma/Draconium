/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Declarative capability ACLs (`Capabilities`) for Draconium host apps.
//!
//! Each hosted app mode declares which privileged host APIs and application
//! commands its renderer is allowed to invoke. Child windows opened from a
//! page receive an attenuated capability set via
//! [`Capabilities::attenuate_for_child`].
//!
//! This module is pure Rust with zero external crate dependencies so it can
//! be unit-tested standalone on any OS with `rustc --edition 2024 --test`.

/// Policy governing which application-specific commands (`HostHandler`) a
/// page is permitted to invoke.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AllowedAppCommands {
    /// No application commands may be invoked (e.g. `--probe` or child popups).
    None,
    /// Only exact command names in this allowlist may be invoked.
    AllowList(Vec<String>),
}

/// Discrete host capability categories enforced before running privileged
/// window/platform operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    ExternalLinks,
    FileDialogs,
    FileDrop,
    LargeFileTransfer,
    SafeStorage,
    DirectoryWatch,
    Notifications,
    NativeMenus,
    WindowSizing,
    OpacityControl,
    Capture,
    ClipboardRead,
    ClipboardWrite,
    Autostart,
    ProtocolClient,
    SiteData,
    ChildWindows,
    WindowMessaging,
}

impl Capability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExternalLinks => "external_links",
            Self::FileDialogs => "file_dialogs",
            Self::FileDrop => "file_drop",
            Self::LargeFileTransfer => "large_file_transfer",
            Self::SafeStorage => "safe_storage",
            Self::DirectoryWatch => "directory_watch",
            Self::Notifications => "notifications",
            Self::NativeMenus => "native_menus",
            Self::WindowSizing => "window_sizing",
            Self::OpacityControl => "opacity_control",
            Self::Capture => "capture",
            Self::ClipboardRead => "clipboard_read",
            Self::ClipboardWrite => "clipboard_write",
            Self::Autostart => "autostart",
            Self::ProtocolClient => "protocol_client",
            Self::SiteData => "site_data",
            Self::ChildWindows => "child_windows",
            Self::WindowMessaging => "window_messaging",
        }
    }
}

/// Per-application capability configuration enforced by the Draconium host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub allow_external_links: bool,
    pub allow_file_dialogs: bool,
    pub allow_file_drop: bool,
    pub allow_large_file_transfer: bool,
    /// Also allow child windows to read files explicitly dropped into them.
    pub allow_child_file_drop: bool,
    pub allow_safe_storage: bool,
    pub allow_directory_watch: bool,
    pub allow_notifications: bool,
    pub allow_native_menus: bool,
    pub allow_window_sizing: bool,
    pub allow_opacity_control: bool,
    pub allow_capture: bool,
    pub allow_clipboard_read: bool,
    pub allow_clipboard_write: bool,
    pub allow_autostart: bool,
    pub allow_protocol_client: bool,
    pub allow_site_data: bool,
    pub allow_child_windows: bool,
    /// Topics available to explicitly connected primary and child pages.
    pub window_message_topics: Vec<String>,
    pub allowed_app_commands: AllowedAppCommands,
}

impl Capabilities {
    /// Locked-down baseline with all privileged host APIs and application
    /// commands disabled (except screenshot capture for diagnostics if opted in).
    pub fn restricted() -> Self {
        Self {
            allow_external_links: false,
            allow_file_dialogs: false,
            allow_file_drop: false,
            allow_large_file_transfer: false,
            allow_child_file_drop: false,
            allow_directory_watch: false,
            allow_safe_storage: false,
            allow_notifications: false,
            allow_native_menus: false,
            allow_window_sizing: false,
            allow_opacity_control: false,
            allow_capture: false,
            allow_clipboard_read: false,
            allow_clipboard_write: false,
            allow_autostart: false,
            allow_protocol_client: false,
            allow_site_data: false,
            allow_child_windows: false,
            window_message_topics: Vec::new(),
            allowed_app_commands: AllowedAppCommands::None,
        }
    }

    /// Standard desktop application baseline enabling custom chrome, dialogs,
    /// drag-and-drop, clipboard, notifications, DPAPI storage, export capture,
    /// external `https:`/`mailto:` links, and attenuated child windows.
    ///
    /// Application commands remain disabled until explicitly granted with
    /// [`Self::with_app_commands`].
    pub fn standard_desktop() -> Self {
        Self {
            allow_external_links: true,
            allow_file_dialogs: true,
            allow_file_drop: true,
            allow_large_file_transfer: false,
            allow_child_file_drop: false,
            allow_directory_watch: false,
            allow_safe_storage: true,
            allow_notifications: true,
            allow_native_menus: false,
            allow_window_sizing: true,
            allow_opacity_control: true,
            allow_capture: true,
            allow_clipboard_read: true,
            allow_clipboard_write: true,
            allow_autostart: false,
            allow_protocol_client: false,
            allow_site_data: false,
            allow_child_windows: true,
            window_message_topics: Vec::new(),
            allowed_app_commands: AllowedAppCommands::None,
        }
    }

    /// Allow a collection of complete command names, such as `["save", "load"]`.
    pub fn with_app_commands<I, S>(mut self, commands: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let list: Vec<String> = commands
            .into_iter()
            .map(|command| command.as_ref().to_owned())
            .collect();
        self.allowed_app_commands = if list.is_empty() {
            AllowedAppCommands::None
        } else {
            AllowedAppCommands::AllowList(list)
        };
        self
    }

    /// Allow exactly one application command.
    pub fn with_app_command(self, command: impl AsRef<str>) -> Self {
        self.with_app_commands([command])
    }

    pub fn with_external_links(mut self, allow: bool) -> Self {
        self.allow_external_links = allow;
        self
    }

    pub fn with_file_dialogs(mut self, allow: bool) -> Self {
        self.allow_file_dialogs = allow;
        self
    }

    /// Permit native copy of an authorized file through a user-selected save destination.
    pub fn with_large_file_transfer(mut self, allow: bool) -> Self {
        self.allow_large_file_transfer = allow;
        self
    }

    pub fn with_file_drop(mut self, allow: bool) -> Self {
        self.allow_file_drop = allow;
        self
    }

    /// Permit child-window drops when file drop is also enabled for the parent.
    pub fn with_child_file_drop(mut self, allow: bool) -> Self {
        self.allow_child_file_drop = allow;
        self
    }

    /// Allow the primary page to pick and watch a local folder.
    pub fn with_directory_watch(mut self, allow: bool) -> Self {
        self.allow_directory_watch = allow;
        self
    }

    pub fn with_safe_storage(mut self, allow: bool) -> Self {
        self.allow_safe_storage = allow;
        self
    }

    pub fn with_notifications(mut self, allow: bool) -> Self {
        self.allow_notifications = allow;
        self
    }

    pub fn with_window_sizing(mut self, allow: bool) -> Self {
        self.allow_window_sizing = allow;
        self
    }

    /// Opt into app-defined native popup menus for this app and its attenuated children.
    pub fn with_native_menus(mut self, allow: bool) -> Self {
        self.allow_native_menus = allow;
        self
    }

    pub fn with_opacity_control(mut self, allow: bool) -> Self {
        self.allow_opacity_control = allow;
        self
    }

    pub fn with_capture(mut self, allow: bool) -> Self {
        self.allow_capture = allow;
        self
    }

    pub fn with_clipboard(mut self, read: bool, write: bool) -> Self {
        self.allow_clipboard_read = read;
        self.allow_clipboard_write = write;
        self
    }

    pub fn with_autostart(mut self, allow: bool) -> Self {
        self.allow_autostart = allow;
        self
    }

    pub fn with_protocol_client(mut self, allow: bool) -> Self {
        self.allow_protocol_client = allow;
        self
    }

    pub fn with_site_data(mut self, allow: bool) -> Self {
        self.allow_site_data = allow;
        self
    }

    pub fn with_child_windows(mut self, allow: bool) -> Self {
        self.allow_child_windows = allow;
        self
    }

    /// Enable explicitly named JSON message topics between a primary page and its children.
    pub fn with_window_message_topics<I, S>(mut self, topics: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.window_message_topics = topics
            .into_iter()
            .filter_map(|topic| {
                let topic = topic.as_ref();
                Self::valid_window_message_topic(topic).then(|| topic.to_owned())
            })
            .collect();
        self.window_message_topics.sort_unstable();
        self.window_message_topics.dedup();
        self
    }

    pub(crate) fn valid_window_message_topic(topic: &str) -> bool {
        !topic.is_empty()
            && topic.len() <= 64
            && topic
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
    }

    pub(crate) fn permits_window_message_topic(&self, topic: &str) -> bool {
        Self::valid_window_message_topic(topic)
            && self
                .window_message_topics
                .iter()
                .any(|allowed| allowed == topic)
    }

    /// Produce an attenuated capability set for child windows (`window.open`
    /// or `Draconium.window.openChild`), stripping sensitive OS persistence,
    /// DPAPI, registry, file-picker, clipboard, and app-command privileges.
    /// File drop is inherited only when the parent explicitly enables it for children.
    pub fn attenuate_for_child(&self) -> Self {
        Self {
            allow_external_links: self.allow_external_links,
            allow_file_dialogs: false,
            allow_file_drop: self.allow_file_drop && self.allow_child_file_drop,
            allow_large_file_transfer: false,
            allow_child_file_drop: false,
            allow_directory_watch: false,
            allow_safe_storage: false,
            allow_notifications: self.allow_notifications,
            allow_native_menus: self.allow_native_menus,
            allow_window_sizing: self.allow_window_sizing,
            allow_opacity_control: false,
            allow_capture: false,
            allow_clipboard_read: false,
            allow_clipboard_write: false,
            allow_autostart: false,
            allow_protocol_client: false,
            allow_site_data: false,
            allow_child_windows: false,
            window_message_topics: self.window_message_topics.clone(),
            allowed_app_commands: AllowedAppCommands::None,
        }
    }

    /// Check whether a discrete [`Capability`] is enabled.
    pub fn check(&self, cap: Capability) -> Result<(), &'static str> {
        let allowed = match cap {
            Capability::ExternalLinks => self.allow_external_links,
            Capability::FileDialogs => self.allow_file_dialogs,
            Capability::FileDrop => self.allow_file_drop,
            Capability::LargeFileTransfer => self.allow_large_file_transfer,
            Capability::SafeStorage => self.allow_safe_storage,
            Capability::DirectoryWatch => self.allow_directory_watch,
            Capability::Notifications => self.allow_notifications,
            Capability::NativeMenus => self.allow_native_menus,
            Capability::WindowSizing => self.allow_window_sizing,
            Capability::OpacityControl => self.allow_opacity_control,
            Capability::Capture => self.allow_capture,
            Capability::ClipboardRead => self.allow_clipboard_read,
            Capability::ClipboardWrite => self.allow_clipboard_write,
            Capability::Autostart => self.allow_autostart,
            Capability::ProtocolClient => self.allow_protocol_client,
            Capability::SiteData => self.allow_site_data,
            Capability::ChildWindows => self.allow_child_windows,
            Capability::WindowMessaging => !self.window_message_topics.is_empty(),
        };
        if allowed { Ok(()) } else { Err(cap.as_str()) }
    }

    /// Check whether a `dn-window:<name>` command is allowed by this policy.
    ///
    /// Accepts either the bare command suffix (e.g. `"open-external"`) or the
    /// prefixed form (`"dn-window:open-external"`).
    pub fn check_window_command_name(&self, command_name: &str) -> Result<(), &'static str> {
        let name = command_name
            .strip_prefix("dn-window:")
            .unwrap_or(command_name);
        match name {
            "drag" | "drag-resize" | "minimize" | "toggle-maximize" | "is-maximized"
            | "set-fullscreen" | "is-fullscreen" | "set-always-on-top" | "focus" | "get-bounds"
            | "set-size" | "chips" | "flyout" | "hide" | "show" => {
                self.check(Capability::WindowSizing)
            }
            "close" | "reload" | "hard-reload" | "zoom-in" | "zoom-out" | "zoom-reset"
            | "get-theme" | "get-platform" | "set-title" | "go-back" | "go-forward"
            | "can-go-back" | "can-go-forward" => Ok(()),
            "open-external" => self.check(Capability::ExternalLinks),
            "set-opacity" | "set-click-through" => self.check(Capability::OpacityControl),
            "capture-png" | "export-html" | "export-pdf" => self.check(Capability::Capture),
            "save-download" | "dialog-open-file" | "dialog-select-folder" | "dialog-save-file" => {
                self.check(Capability::FileDialogs)
            }
            "file-read-text" | "file-read-base64" => {
                if self.allow_file_drop || self.allow_file_dialogs {
                    Ok(())
                } else {
                    Err("file_access")
                }
            }
            "file-copy-to" => {
                self.check(Capability::LargeFileTransfer)?;
                self.check(Capability::FileDialogs)
            }
            "safe-storage-encrypt" | "safe-storage-decrypt" => self.check(Capability::SafeStorage),
            "directory-watch-start" | "directory-watch-poll" | "directory-watch-stop" => {
                self.check(Capability::DirectoryWatch)
            }
            "notify" | "request-user-attention" => self.check(Capability::Notifications),
            "clipboard-read-text" | "clipboard-read-html" | "clipboard-read-image" => {
                self.check(Capability::ClipboardRead)
            }
            "clipboard-write-text"
            | "clipboard-write-html"
            | "clipboard-write-image"
            | "clipboard-clear" => self.check(Capability::ClipboardWrite),
            "autostart-get" | "autostart-set" => self.check(Capability::Autostart),
            "show-native-menu" => self.check(Capability::NativeMenus),
            "protocol-client-set" | "protocol-client-remove" => {
                self.check(Capability::ProtocolClient)
            }
            "session-list-site-data"
            | "session-clear-site-data"
            | "session-clear-cookies"
            | "session-clear-cache" => self.check(Capability::SiteData),
            "open-child-window" => self.check(Capability::ChildWindows),
            "window-message-connect" | "window-message-peers" | "window-message-send" => {
                self.check(Capability::WindowMessaging)
            }
            _ => Err("unknown_window_command"),
        }
    }

    /// Check whether an application command (`HostHandler::handle_request`) is
    /// permitted by [`Self::allowed_app_commands`].
    pub fn check_app_command(&self, command: &str) -> Result<(), String> {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return Err("Empty command names are not permitted".to_owned());
        }
        match &self.allowed_app_commands {
            AllowedAppCommands::None => Err(format!("capability denied: app_command ({trimmed})")),
            AllowedAppCommands::AllowList(list) => {
                if list.iter().any(|allowed| allowed == trimmed) {
                    Ok(())
                } else {
                    Err(format!("capability denied: app_command ({trimmed})"))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_message_topics_are_opt_in_and_exact() {
        assert_eq!(
            Capabilities::standard_desktop().check_window_command_name("window-message-send"),
            Err("window_messaging")
        );
        let parent = Capabilities::restricted().with_window_message_topics([
            "inspect.ready",
            "inspect.ready",
            "invalid topic",
        ]);
        for caps in [&parent, &parent.attenuate_for_child()] {
            assert!(
                caps.check_window_command_name("window-message-connect")
                    .is_ok()
            );
            assert!(caps.permits_window_message_topic("inspect.ready"));
            assert!(!caps.permits_window_message_topic("inspect"));
            assert!(!caps.permits_window_message_topic("invalid topic"));
            assert_eq!(caps.window_message_topics.len(), 1);
        }
    }

    #[test]
    fn draft_commands_follow_default_denial_and_child_attenuation() {
        let parent = Capabilities::standard_desktop()
            .with_directory_watch(true)
            .with_large_file_transfer(true)
            .with_native_menus(true)
            .with_window_message_topics(["topic"]);
        let child = parent.attenuate_for_child();
        for (command, child_allowed) in [
            ("file-copy-to", false),
            ("directory-watch-start", false),
            ("directory-watch-poll", false),
            ("directory-watch-stop", false),
            ("show-native-menu", true),
            ("window-message-connect", true),
            ("window-message-peers", true),
            ("window-message-send", true),
        ] {
            assert!(
                Capabilities::restricted()
                    .check_window_command_name(command)
                    .is_err()
            );
            assert!(
                Capabilities::standard_desktop()
                    .check_window_command_name(command)
                    .is_err()
            );
            assert!(parent.check_window_command_name(command).is_ok());
            assert_eq!(
                child.check_window_command_name(command).is_ok(),
                child_allowed
            );
        }
        assert_eq!(
            parent
                .clone()
                .with_file_dialogs(false)
                .check_window_command_name("file-copy-to"),
            Err("file_dialogs")
        );
        assert!(Capabilities::valid_window_message_topic(&"z".repeat(64)));
        assert!(!Capabilities::valid_window_message_topic(&"z".repeat(65)));
    }

    #[test]
    fn single_command_builder_uses_the_whole_name() {
        let caps = Capabilities::restricted().with_app_command("save_note");
        assert!(caps.check_app_command("save_note").is_ok());
        assert!(caps.check_app_command("s").is_err());
    }

    #[test]
    fn native_menus_require_explicit_opt_in() {
        let base = Capabilities::standard_desktop();
        assert_eq!(
            base.check_window_command_name("show-native-menu"),
            Err("native_menus")
        );
        let enabled = base.with_native_menus(true);
        assert!(
            enabled
                .check_window_command_name("show-native-menu")
                .is_ok()
        );
        let child = enabled.attenuate_for_child();
        assert!(child.check_window_command_name("show-native-menu").is_ok());
        assert!(!child.allow_file_dialogs);
    }

    #[test]
    fn child_drops_require_both_parent_permissions() {
        let parent = Capabilities::restricted().with_file_drop(true);
        assert!(!parent.attenuate_for_child().allow_file_drop);
        let parent = parent.with_child_file_drop(true);
        let child = parent.attenuate_for_child();
        assert!(child.allow_file_drop);
        assert!(!child.allow_file_dialogs);
        assert!(child.check_window_command_name("file-read-text").is_ok());
        assert!(!child.attenuate_for_child().allow_file_drop);
        assert!(
            !parent
                .with_file_drop(false)
                .attenuate_for_child()
                .allow_file_drop
        );
    }

    #[test]
    fn standard_desktop_and_builders_allow_expected_commands_and_chrome() {
        let caps = Capabilities::standard_desktop()
            .with_autostart(true)
            .with_site_data(true)
            .with_app_commands(["list_notes", "save_note"]);
        assert!(caps.check_app_command("list_notes").is_ok());
        assert!(caps.check_app_command("save_note").is_ok());
        assert!(caps.check_app_command("echo").is_err());

        assert!(caps.check_window_command_name("minimize").is_ok());
        assert!(caps.check_window_command_name("toggle-maximize").is_ok());
        assert!(caps.check_window_command_name("drag-resize").is_ok());
        for command in [
            "set-fullscreen",
            "is-fullscreen",
            "set-always-on-top",
            "focus",
            "get-bounds",
            "set-size",
            "request-user-attention",
            "set-title",
            "go-back",
            "go-forward",
            "can-go-back",
            "can-go-forward",
        ] {
            assert!(caps.check_window_command_name(command).is_ok(), "{command}");
        }
        assert!(caps.check_window_command_name("dialog-open-file").is_ok());
        assert!(caps.check_window_command_name("file-read-text").is_ok());
        assert!(
            caps.check_window_command_name("clipboard-write-html")
                .is_ok()
        );
        assert!(
            caps.check_window_command_name("safe-storage-encrypt")
                .is_ok()
        );
        assert!(caps.check_window_command_name("autostart-get").is_ok());
        assert!(
            caps.check_window_command_name("session-list-site-data")
                .is_ok()
        );
        assert!(
            caps.check_window_command_name("protocol-client-set")
                .is_err()
        );
    }

    #[test]
    fn restricted_defaults_and_selective_opt_in() {
        let restricted = Capabilities::restricted();
        for command in [
            "set-fullscreen",
            "is-fullscreen",
            "set-always-on-top",
            "focus",
            "get-bounds",
            "set-size",
            "request-user-attention",
        ] {
            assert!(
                restricted.check_window_command_name(command).is_err(),
                "{command}"
            );
        }
        for command in [
            "set-title",
            "go-back",
            "go-forward",
            "can-go-back",
            "can-go-forward",
        ] {
            assert!(
                restricted.check_window_command_name(command).is_ok(),
                "{command}"
            );
        }

        let minimal = Capabilities::restricted()
            .with_window_sizing(true)
            .with_capture(true)
            .with_app_commands(["echo", "host_info"]);
        assert!(minimal.check_app_command("echo").is_ok());
        assert!(minimal.check_app_command("host_info").is_ok());
        assert!(minimal.check_app_command("save_note").is_err());
        assert!(minimal.check_window_command_name("open-external").is_err());
        assert!(
            minimal
                .check_window_command_name("dialog-open-file")
                .is_err()
        );
        assert!(minimal.check_window_command_name("file-read-text").is_err());
        assert!(minimal.check_window_command_name("set-fullscreen").is_ok());
        assert!(
            minimal
                .check_window_command_name("request-user-attention")
                .is_err()
        );
        for command in [
            "set-title",
            "go-back",
            "go-forward",
            "can-go-back",
            "can-go-forward",
        ] {
            assert!(
                minimal.check_window_command_name(command).is_ok(),
                "{command}"
            );
        }
        let opted_in = Capabilities::restricted()
            .with_window_sizing(true)
            .with_notifications(true);
        assert!(opted_in.check_window_command_name("set-fullscreen").is_ok());
        assert!(
            opted_in
                .check_window_command_name("request-user-attention")
                .is_ok()
        );
        assert!(
            minimal
                .check_window_command_name("safe-storage-encrypt")
                .is_err()
        );

        let locked = Capabilities::restricted().with_capture(true);
        assert!(locked.check_app_command("echo").is_err());
        assert!(locked.check_window_command_name("drag").is_err());
        assert!(locked.check_window_command_name("capture-png").is_ok());
        assert!(locked.check_window_command_name("get-platform").is_ok());
    }

    #[test]
    fn large_file_transfer_is_opt_in_with_dialogs_and_never_inherited() {
        let default = Capabilities::standard_desktop();
        assert!(default.check_window_command_name("file-copy-to").is_err());
        let transfer = Capabilities::restricted().with_large_file_transfer(true);
        assert!(transfer.check_window_command_name("file-copy-to").is_err());
        let enabled = transfer.with_file_dialogs(true);
        assert!(enabled.check_window_command_name("file-copy-to").is_ok());
        assert!(
            enabled
                .attenuate_for_child()
                .check_window_command_name("file-copy-to")
                .is_err()
        );
    }

    #[test]
    fn attenuate_for_child_strips_sensitive_privileges() {
        let parent = Capabilities::standard_desktop()
            .with_autostart(true)
            .with_site_data(true)
            .with_app_commands(["list_notes"]);
        let child = parent.attenuate_for_child();
        assert!(child.check_window_command_name("open-external").is_ok());
        assert!(child.check_window_command_name("notify").is_ok());
        for command in [
            "set-fullscreen",
            "is-fullscreen",
            "set-always-on-top",
            "focus",
            "get-bounds",
            "set-size",
            "request-user-attention",
            "set-title",
            "go-back",
            "go-forward",
            "can-go-back",
            "can-go-forward",
        ] {
            assert!(
                child.check_window_command_name(command).is_ok(),
                "{command}"
            );
        }
        assert!(
            child
                .check_window_command_name("safe-storage-encrypt")
                .is_err()
        );
        assert!(child.check_window_command_name("dialog-open-file").is_err());
        assert!(child.check_window_command_name("file-read-text").is_err());
        assert!(
            child
                .check_window_command_name("clipboard-read-text")
                .is_err()
        );
        assert!(child.check_window_command_name("autostart-set").is_err());
        assert!(
            child
                .check_window_command_name("protocol-client-set")
                .is_err()
        );
        assert!(
            child
                .check_window_command_name("session-clear-cookies")
                .is_err()
        );
        assert!(
            child
                .check_window_command_name("open-child-window")
                .is_err()
        );
        assert!(child.check_app_command("list_notes").is_err());
    }

    #[test]
    fn directory_watch_is_opt_in_and_never_inherited() {
        for command in [
            "directory-watch-start",
            "directory-watch-poll",
            "directory-watch-stop",
        ] {
            let standard = Capabilities::standard_desktop();
            assert!(standard.check_window_command_name(command).is_err());
            let enabled = standard.with_directory_watch(true);
            assert!(enabled.check_window_command_name(command).is_ok());
            assert!(
                enabled
                    .attenuate_for_child()
                    .check_window_command_name(command)
                    .is_err()
            );
        }
    }
}
