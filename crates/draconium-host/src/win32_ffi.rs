/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Consolidated Win32 FFI types, `#[repr(C)]` structures, constants, and
//! `unsafe extern "system"` declarations for Windows targets.
//!
//! Centralizing these ABI definitions ensures every Draconium module shares a
//! single authoritative signature for each Win32 struct and function.

#![allow(non_camel_case_types, non_snake_case)]

use std::ffi::c_void;

pub type Hwnd = isize;
pub type Hinstance = isize;
pub type Hicon = isize;
pub type Hcursor = isize;
pub type Hbrush = isize;
pub type Hmenu = *mut c_void;
pub type Handle = *mut c_void;
pub type Hkey = isize;
pub type ColorRef = u32;

pub const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
pub const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CopyDataStruct {
    pub dw_data: usize,
    pub cb_data: u32,
    pub lp_data: *const c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CryptIntegerBlob {
    pub cb_data: u32,
    pub pb_data: *mut u8,
}

#[repr(C)]
#[cfg_attr(target_arch = "x86", repr(packed(1)))]
pub struct OpenFileNameW {
    pub l_struct_size: u32,
    pub hwnd_owner: Hwnd,
    pub h_instance: Hinstance,
    pub lpstr_filter: *const u16,
    pub lpstr_custom_filter: *mut u16,
    pub n_max_cust_filter: u32,
    pub n_filter_index: u32,
    pub lpstr_file: *mut u16,
    pub n_max_file: u32,
    pub lpstr_file_title: *mut u16,
    pub n_max_file_title: u32,
    pub lpstr_initial_dir: *const u16,
    pub lpstr_title: *const u16,
    pub flags: u32,
    pub n_file_offset: u16,
    pub n_file_extension: u16,
    pub lpstr_def_ext: *const u16,
    pub l_cust_data: isize,
    pub lpfn_hook: *const c_void,
    pub lp_template_name: *const u16,
    pub pv_reserved: *mut c_void,
    pub dw_reserved: u32,
    pub flags_ex: u32,
}

#[repr(C)]
#[cfg_attr(target_arch = "x86", repr(packed(1)))]
pub struct ChooseColorW {
    pub l_struct_size: u32,
    pub hwnd_owner: Hwnd,
    pub h_instance: Hwnd,
    pub rgb_result: ColorRef,
    pub lp_cust_colors: *mut ColorRef,
    pub flags: u32,
    pub l_cust_data: isize,
    pub lpfn_hook: *const c_void,
    pub lp_template_name: *const u16,
}

#[repr(C)]
pub struct WndClassExW {
    pub cb_size: u32,
    pub style: u32,
    pub lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
    pub cb_cls_extra: i32,
    pub cb_wnd_extra: i32,
    pub h_instance: Hinstance,
    pub h_icon: Hicon,
    pub h_cursor: Hcursor,
    pub hbr_background: Hbrush,
    pub lpsz_menu_name: *const u16,
    pub lpsz_class_name: *const u16,
    pub h_icon_sm: Hicon,
}

#[repr(C)]
pub struct Msg {
    pub hwnd: Hwnd,
    pub message: u32,
    pub w_param: usize,
    pub l_param: isize,
    pub time: u32,
    pub pt: Point,
}

#[repr(C)]
#[cfg_attr(target_arch = "x86", repr(packed(1)))]
pub struct NotifyIconDataW {
    pub cb_size: u32,
    pub h_wnd: Hwnd,
    pub u_id: u32,
    pub u_flags: u32,
    pub u_callback_message: u32,
    pub h_icon: Hicon,
    pub sz_tip: [u16; 128],
    pub dw_state: u32,
    pub dw_state_mask: u32,
    pub sz_info: [u16; 256],
    pub u_timeout_or_version: u32,
    pub sz_info_title: [u16; 64],
    pub dw_info_flags: u32,
    pub guid_item: Guid,
    pub h_balloon_icon: Hicon,
}

#[repr(C)]
pub struct InitCommonControls {
    pub size: u32,
    pub classes: u32,
}

#[repr(C)]
pub struct ToolInfo {
    pub size: u32,
    pub flags: u32,
    pub hwnd: Hwnd,
    pub id: usize,
    pub bounds: Rect,
    pub instance: Hinstance,
    pub text: *mut u16,
    pub param: isize,
    pub reserved: *mut c_void,
}

#[link(name = "bcrypt")]
unsafe extern "system" {
    pub fn BCryptGenRandom(
        h_algorithm: *mut c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn GetModuleHandleW(module_name: *const u16) -> Hinstance;
    pub fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    pub fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    pub fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
    pub fn GlobalUnlock(hmem: *mut c_void) -> i32;
    pub fn GlobalSize(hmem: *mut c_void) -> usize;
    pub fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
    pub fn CreateMutexW(
        mutex_attributes: *const c_void,
        initial_owner: i32,
        name: *const u16,
    ) -> Handle;
    pub fn CloseHandle(object: Handle) -> i32;
    pub fn GetLastError() -> u32;
    pub fn FindFirstChangeNotificationW(path: *const u16, subtree: i32, filter: u32) -> Handle;
    pub fn FindNextChangeNotification(handle: Handle) -> i32;
    pub fn FindCloseChangeNotification(handle: Handle) -> i32;
    pub fn GetDriveTypeW(root: *const u16) -> u32;
    pub fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
}

#[link(name = "user32")]
unsafe extern "system" {
    pub fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    pub fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Hmenu,
        instance: Hinstance,
        param: *mut c_void,
    ) -> Hwnd;
    pub fn DestroyWindow(hwnd: Hwnd) -> i32;
    pub fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> isize;
    pub fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
    pub fn TranslateMessage(msg: *const Msg) -> i32;
    pub fn DispatchMessageW(msg: *const Msg) -> isize;
    pub fn PostQuitMessage(exit_code: i32);
    pub fn SendMessageW(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
    pub fn PostMessageW(hwnd: Hwnd, msg: u32, wparam: usize, lparam: isize) -> i32;
    pub fn SendMessageTimeoutW(
        hwnd: Hwnd,
        msg: u32,
        wparam: usize,
        lparam: isize,
        flags: u32,
        timeout: u32,
        result: *mut usize,
    ) -> isize;
    pub fn SetWindowLongPtrW(hwnd: Hwnd, index: i32, new_long: isize) -> isize;
    pub fn GetWindowLongPtrW(hwnd: Hwnd, index: i32) -> isize;
    pub fn SetLayeredWindowAttributes(
        hwnd: Hwnd,
        cr_key: ColorRef,
        b_alpha: u8,
        dw_flags: u32,
    ) -> i32;
    pub fn LoadIconW(instance: Hinstance, icon_name: *const u16) -> Hicon;
    pub fn CreatePopupMenu() -> Hmenu;
    pub fn AppendMenuW(hmenu: Hmenu, flags: u32, id_new_item: usize, new_item: *const u16) -> i32;
    pub fn TrackPopupMenuEx(
        hmenu: Hmenu,
        flags: u32,
        x: i32,
        y: i32,
        hwnd: Hwnd,
        lptpm: *const c_void,
    ) -> i32;
    pub fn DestroyMenu(hmenu: Hmenu) -> i32;
    pub fn MessageBoxW(hwnd: Hwnd, text: *const u16, caption: *const u16, utype: u32) -> i32;
    pub fn ClientToScreen(hwnd: Hwnd, point: *mut Point) -> i32;
    pub fn ScreenToClient(hwnd: Hwnd, point: *mut Point) -> i32;
    pub fn GetClientRect(hwnd: Hwnd, rect: *mut Rect) -> i32;
    pub fn GetCursorPos(point: *mut Point) -> i32;
    pub fn GetForegroundWindow() -> Hwnd;
    pub fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    pub fn IsWindowVisible(hwnd: Hwnd) -> i32;
    pub fn IsIconic(hwnd: Hwnd) -> i32;
    pub fn RegisterHotKey(hwnd: Hwnd, id: i32, modifiers: u32, vk: u32) -> i32;
    pub fn UnregisterHotKey(hwnd: Hwnd, id: i32) -> i32;
    pub fn SetTimer(hwnd: Hwnd, id_event: usize, elapse: u32, timer_func: *const c_void) -> usize;
    pub fn KillTimer(hwnd: Hwnd, id_event: usize) -> i32;
    pub fn OpenClipboard(hwnd_new_owner: Hwnd) -> i32;
    pub fn CloseClipboard() -> i32;
    pub fn EmptyClipboard() -> i32;
    pub fn GetClipboardData(format: u32) -> *mut c_void;
    pub fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
    pub fn IsClipboardFormatAvailable(format: u32) -> i32;
    pub fn RegisterClipboardFormatW(format: *const u16) -> u32;
    pub fn FindWindowExW(
        parent: Hwnd,
        child_after: Hwnd,
        class_name: *const u16,
        window_name: *const u16,
    ) -> Hwnd;
}

#[link(name = "comctl32")]
unsafe extern "system" {
    pub fn InitCommonControlsEx(controls: *const InitCommonControls) -> i32;
}

#[link(name = "comdlg32")]
unsafe extern "system" {
    pub fn GetOpenFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    pub fn CommDlgExtendedError() -> u32;
    pub fn GetSaveFileNameW(lpofn: *mut OpenFileNameW) -> i32;
    pub fn ChooseColorW(lpcc: *mut ChooseColorW) -> i32;
}

#[link(name = "shell32")]
unsafe extern "system" {
    pub fn ShellExecuteW(
        hwnd: Hwnd,
        operation: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show_cmd: i32,
    ) -> isize;
    pub fn Shell_NotifyIconW(message: u32, data: *const NotifyIconDataW) -> i32;
}

#[link(name = "ole32")]
unsafe extern "system" {
    pub fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
    pub fn CoUninitialize();
    pub fn CoCreateInstance(
        rclsid: *const Guid,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32;
    pub fn CoTaskMemFree(pv: *mut c_void);
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    pub fn DwmSetWindowAttribute(
        hwnd: Hwnd,
        dw_attribute: u32,
        pv_attribute: *const c_void,
        cb_attribute: u32,
    ) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    pub fn RegGetValueW(
        hkey: Hkey,
        sub_key: *const u16,
        value: *const u16,
        flags: u32,
        out_type: *mut u32,
        data: *mut c_void,
        data_len: *mut u32,
    ) -> u32;
    pub fn RegCreateKeyExW(
        hkey: Hkey,
        sub_key: *const u16,
        reserved: u32,
        class: *const u16,
        options: u32,
        sam_desired: u32,
        security_attributes: *const c_void,
        out_result: *mut Hkey,
        out_disposition: *mut u32,
    ) -> u32;
    pub fn RegOpenKeyExW(
        hkey: Hkey,
        sub_key: *const u16,
        options: u32,
        sam_desired: u32,
        out_result: *mut Hkey,
    ) -> u32;
    pub fn RegSetValueExW(
        hkey: Hkey,
        value_name: *const u16,
        reserved: u32,
        dw_type: u32,
        data: *const u8,
        cb_data: u32,
    ) -> u32;
    pub fn RegDeleteValueW(hkey: Hkey, value_name: *const u16) -> u32;
    pub fn RegDeleteTreeW(hkey: Hkey, sub_key: *const u16) -> u32;
    pub fn RegCloseKey(hkey: Hkey) -> u32;
}

#[link(name = "crypt32")]
unsafe extern "system" {
    pub fn CryptProtectData(
        data_in: *const CryptIntegerBlob,
        data_descr: *const u16,
        optional_entropy: *const CryptIntegerBlob,
        reserved: *const c_void,
        prompt_struct: *const c_void,
        flags: u32,
        data_out: *mut CryptIntegerBlob,
    ) -> i32;
    pub fn CryptUnprotectData(
        data_in: *const CryptIntegerBlob,
        data_descr: *mut *mut u16,
        optional_entropy: *const CryptIntegerBlob,
        reserved: *const c_void,
        prompt_struct: *const c_void,
        flags: u32,
        data_out: *mut CryptIntegerBlob,
    ) -> i32;
}
