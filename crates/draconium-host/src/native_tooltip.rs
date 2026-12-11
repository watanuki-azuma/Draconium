/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! One owned, non-activating tracking tooltip per window.
//!
//! Pure text sanitization, scaling, and client-bounds validation helpers live
//! outside `#[cfg(target_os = "windows")]` so they can be unit-tested on any
//! OS via `rustc --edition 2024 --test`.

#[cfg(not(test))]
use crate::native_menu;
#[cfg(test)]
#[allow(dead_code)]
#[path = "native_menu.rs"]
mod native_menu;

#[cfg(all(target_os = "windows", not(test)))]
use crate::win32_ffi;
#[cfg(all(target_os = "windows", test))]
#[allow(dead_code)]
#[path = "win32_ffi.rs"]
mod win32_ffi;

const MAX_TEXT_CHARS: usize = 600;
const MIN_TOOLTIP_SCALE: f64 = 0.5;
const MAX_TOOLTIP_SCALE: f64 = 8.0;
const BASE_MAX_TIP_WIDTH_PX: f64 = 360.0;

pub(crate) fn clamp_tooltip_scale(scale: f64) -> f64 {
    scale.clamp(MIN_TOOLTIP_SCALE, MAX_TOOLTIP_SCALE)
}

pub(crate) fn validate_tooltip_show_args(owner: isize, scale: f64) -> Option<f64> {
    if owner == 0 || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    Some(clamp_tooltip_scale(scale))
}

pub(crate) fn max_tip_width_px(scale: f64) -> isize {
    (BASE_MAX_TIP_WIDTH_PX * clamp_tooltip_scale(scale)).round() as isize
}

pub(crate) fn cursor_inside_client_bounds(
    client_x: i32,
    client_y: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
) -> bool {
    client_x >= left && client_y >= top && client_x < right && client_y < bottom
}

pub(crate) fn encode_tooltip_text(text: &str) -> Option<Vec<u16>> {
    let label: String = text
        .chars()
        .take(MAX_TEXT_CHARS)
        .map(|c| match c {
            '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}' => ' ',
            c if !native_menu::is_native_label_character(c) => '\u{FFFD}',
            c => c,
        })
        .collect();
    let label = label.trim();
    (!label.is_empty()).then(|| label.encode_utf16().chain([0]).collect())
}

pub(crate) fn tooltip_tracking_position(x: i32, y: i32, scale: f64) -> Option<isize> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let scale = clamp_tooltip_scale(scale);
    let x = i16::try_from(x.saturating_add((12.0 * scale).round() as i32)).ok()?;
    let y = i16::try_from(y.saturating_add((20.0 * scale).round() as i32)).ok()?;
    Some((u32::from(x as u16) | (u32::from(y as u16) << 16)) as isize)
}

#[cfg(target_os = "windows")]
#[cfg_attr(test, allow(dead_code))]
mod win32 {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use std::sync::OnceLock;

    use super::win32_ffi::{
        CreateWindowExW, DestroyWindow, GetClientRect, GetCursorPos, GetForegroundWindow,
        InitCommonControls, InitCommonControlsEx, IsIconic, IsWindowVisible, Point, Rect,
        ScreenToClient, SendMessageW, ToolInfo,
    };
    use super::{
        cursor_inside_client_bounds, encode_tooltip_text, max_tip_width_px,
        tooltip_tracking_position, validate_tooltip_show_args,
    };

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const TTS_NOPREFIX: u32 = 0x02;
    const TTF_TRACK: u32 = 0x0020;
    const TTF_ABSOLUTE: u32 = 0x0080;
    const TTF_TRANSPARENT: u32 = 0x0100;
    const WM_USER: u32 = 0x0400;
    const TTM_ADDTOOLW: u32 = WM_USER + 50;
    const TTM_TRACKACTIVATE: u32 = WM_USER + 17;
    const TTM_TRACKPOSITION: u32 = WM_USER + 18;
    const TTM_SETMAXTIPWIDTH: u32 = WM_USER + 24;
    const ICC_WIN95_CLASSES: u32 = 0x00FF;
    const TOOLTIPS_CLASS: &[u16] = &[
        b't' as u16,
        b'o' as u16,
        b'o' as u16,
        b'l' as u16,
        b't' as u16,
        b'i' as u16,
        b'p' as u16,
        b's' as u16,
        b'_' as u16,
        b'c' as u16,
        b'l' as u16,
        b'a' as u16,
        b's' as u16,
        b's' as u16,
        b'3' as u16,
        b'2' as u16,
        0,
    ];
    static COMMON_CONTROLS_READY: OnceLock<bool> = OnceLock::new();

    pub(crate) struct NativeTooltip {
        hwnd: isize,
        // The control may use this buffer while the tool is registered.
        _text: Vec<u16>,
    }

    impl NativeTooltip {
        pub(crate) fn show(owner: isize, text: &str, scale: f64) -> Option<Self> {
            let scale = validate_tooltip_show_args(owner, scale)?;
            let mut text = encode_tooltip_text(text)?;
            let mut cursor = Point::default();
            let mut bounds = Rect::default();
            // SAFETY: called on the owner/window UI thread; all Win32 output and
            // TOOLINFOW pointers refer to valid objects for the whole synchronous call.
            unsafe {
                if GetForegroundWindow() != owner
                    || IsWindowVisible(owner) == 0
                    || IsIconic(owner) != 0
                    || GetCursorPos(&mut cursor) == 0
                    || GetClientRect(owner, &mut bounds) == 0
                {
                    return None;
                }
                let mut client = cursor;
                if ScreenToClient(owner, &mut client) == 0
                    || !cursor_inside_client_bounds(
                        client.x,
                        client.y,
                        bounds.left,
                        bounds.top,
                        bounds.right,
                        bounds.bottom,
                    )
                {
                    return None;
                }
                let controls_ok = *COMMON_CONTROLS_READY.get_or_init(|| {
                    let classes = InitCommonControls {
                        size: size_of::<InitCommonControls>() as u32,
                        classes: ICC_WIN95_CLASSES,
                    };
                    InitCommonControlsEx(&classes) != 0
                });
                if !controls_ok {
                    return None;
                }

                let position = tooltip_tracking_position(cursor.x, cursor.y, scale)?;
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                    TOOLTIPS_CLASS.as_ptr(),
                    ptr::null(),
                    WS_POPUP | TTS_NOPREFIX,
                    0,
                    0,
                    0,
                    0,
                    owner,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                );
                if hwnd == 0 {
                    return None;
                }
                let mut tool = ToolInfo {
                    // Omit the reserved V3 tail, as older common controls expect.
                    size: (size_of::<ToolInfo>() - size_of::<*mut c_void>()) as u32,
                    flags: TTF_TRACK | TTF_ABSOLUTE | TTF_TRANSPARENT,
                    hwnd: owner,
                    id: 1,
                    bounds: Rect::default(),
                    instance: 0,
                    text: text.as_mut_ptr(),
                    param: 0,
                    reserved: ptr::null_mut(),
                };
                let pointer = (&mut tool as *mut ToolInfo) as isize;
                if SendMessageW(hwnd, TTM_ADDTOOLW, 0, pointer) == 0 {
                    DestroyWindow(hwnd);
                    return None;
                }
                SendMessageW(hwnd, TTM_SETMAXTIPWIDTH, 0, max_tip_width_px(scale));
                SendMessageW(hwnd, TTM_TRACKPOSITION, 0, position);
                SendMessageW(hwnd, TTM_TRACKACTIVATE, 1, pointer);
                Some(Self { hwnd, _text: text })
            }
        }
    }

    impl Drop for NativeTooltip {
        fn drop(&mut self) {
            // SAFETY: the control is created and destroyed on the owner's UI thread.
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

#[cfg(target_os = "windows")]
#[cfg_attr(test, allow(unused_imports, dead_code))]
pub(crate) use win32::NativeTooltip;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_bounded_utf16_with_one_terminator() {
        assert!(encode_tooltip_text(" \n\u{2028}").is_none());
        let units = encode_tooltip_text("A\0\u{202e}\n界").unwrap();
        assert_eq!(
            units,
            "A\u{FFFD}\u{FFFD} 界"
                .encode_utf16()
                .chain([0])
                .collect::<Vec<_>>()
        );
        let many = encode_tooltip_text(&("😀".repeat(MAX_TEXT_CHARS) + "X")).unwrap();
        assert_eq!(many.len(), 2 * MAX_TEXT_CHARS + 1);
        assert_eq!(many.last(), Some(&0));
    }

    #[test]
    fn tracking_coordinates_must_fit_signed_words() {
        assert!(
            tooltip_tracking_position(i32::from(i16::MAX) - 12, i32::from(i16::MIN) - 20, 1.0)
                .is_some()
        );
        assert!(tooltip_tracking_position(i32::from(i16::MAX) - 11, 0, 1.0).is_none());
        assert!(tooltip_tracking_position(0, i32::from(i16::MIN) - 21, 1.0).is_none());
        assert!(tooltip_tracking_position(0, 0, f64::NAN).is_none());
        assert!(tooltip_tracking_position(0, 0, 0.0).is_none());
        assert!(tooltip_tracking_position(0, 0, -1.5).is_none());
        assert!(tooltip_tracking_position(i32::MAX, 0, 8.0).is_none());
    }

    #[test]
    fn validate_args_and_scale_clamping() {
        assert_eq!(validate_tooltip_show_args(0, 1.0), None);
        assert_eq!(validate_tooltip_show_args(123, 0.0), None);
        assert_eq!(validate_tooltip_show_args(123, -1.0), None);
        assert_eq!(validate_tooltip_show_args(123, f64::NAN), None);
        assert_eq!(validate_tooltip_show_args(123, f64::INFINITY), None);
        assert_eq!(validate_tooltip_show_args(123, 0.2), Some(0.5));
        assert_eq!(validate_tooltip_show_args(123, 1.5), Some(1.5));
        assert_eq!(validate_tooltip_show_args(123, 16.0), Some(8.0));

        assert_eq!(clamp_tooltip_scale(0.1), 0.5);
        assert_eq!(clamp_tooltip_scale(2.0), 2.0);
        assert_eq!(clamp_tooltip_scale(12.0), 8.0);
        assert_eq!(max_tip_width_px(0.25), 180);
        assert_eq!(max_tip_width_px(1.0), 360);
        assert_eq!(max_tip_width_px(2.0), 720);
        assert_eq!(max_tip_width_px(20.0), 2880);
    }

    #[test]
    fn client_bounds_check_is_half_open() {
        assert!(cursor_inside_client_bounds(0, 0, 0, 0, 100, 50));
        assert!(cursor_inside_client_bounds(99, 49, 0, 0, 100, 50));
        assert!(!cursor_inside_client_bounds(-1, 0, 0, 0, 100, 50));
        assert!(!cursor_inside_client_bounds(0, -1, 0, 0, 100, 50));
        assert!(!cursor_inside_client_bounds(100, 49, 0, 0, 100, 50));
        assert!(!cursor_inside_client_bounds(99, 50, 0, 0, 100, 50));
    }
}
