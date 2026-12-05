/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! One owned, non-activating tracking tooltip per window.

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::OnceLock;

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

#[repr(C)]
struct InitCommonControls {
    size: u32,
    classes: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[derive(Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct ToolInfo {
    size: u32,
    flags: u32,
    hwnd: isize,
    id: usize,
    bounds: Rect,
    instance: isize,
    text: *mut u16,
    param: isize,
    reserved: *mut c_void,
}

#[link(name = "comctl32")]
unsafe extern "system" {
    fn InitCommonControlsEx(controls: *const InitCommonControls) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowExW(
        ex_style: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        owner: isize,
        menu: *mut c_void,
        instance: isize,
        param: *mut c_void,
    ) -> isize;
    fn DestroyWindow(hwnd: isize) -> i32;
    fn SendMessageW(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> isize;
    fn GetForegroundWindow() -> isize;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn IsIconic(hwnd: isize) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
    fn ScreenToClient(hwnd: isize, point: *mut Point) -> i32;
    fn GetClientRect(hwnd: isize, rect: *mut Rect) -> i32;
}

pub(crate) struct NativeTooltip {
    hwnd: isize,
    // The control may use this buffer while the tool is registered.
    _text: Vec<u16>,
}

impl NativeTooltip {
    pub(crate) fn show(owner: isize, text: &str, scale: f64) -> Option<Self> {
        if owner == 0 || !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let mut text = crate::embedder_ui::encode_tooltip_text(text)?;
        let scale = scale.clamp(0.5, 8.0);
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
                || client.x < bounds.left
                || client.y < bounds.top
                || client.x >= bounds.right
                || client.y >= bounds.bottom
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

            let position =
                crate::embedder_ui::tooltip_tracking_position(cursor.x, cursor.y, scale)?;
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
            SendMessageW(
                hwnd,
                TTM_SETMAXTIPWIDTH,
                0,
                (360.0 * scale).round() as isize,
            );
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
