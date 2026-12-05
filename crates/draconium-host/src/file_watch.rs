// SPDX-License-Identifier: MPL-2.0

use std::path::PathBuf;

#[cfg(windows)]
use std::collections::BTreeMap;
#[cfg(windows)]
const MAX_WATCHES: usize = 8;

/// One registry per WebView. On Windows, the kernel coalesces changes into
/// a signaled bit, so the host does not queue paths, events, or worker tasks.
#[derive(Default)]
pub(crate) struct DirectoryWatches {
    #[cfg(windows)]
    handles: BTreeMap<u64, win::ChangeNotification>,
    #[cfg(windows)]
    next_id: u64,
}

impl DirectoryWatches {
    pub(crate) fn check_start(&self) -> Result<(), String> {
        #[cfg(windows)]
        {
            if self.handles.len() >= MAX_WATCHES {
                return Err("directory watch limit reached".to_owned());
            }
            Ok(())
        }
        #[cfg(not(windows))]
        Err("directory watches are not supported on this OS".to_owned())
    }

    pub(crate) fn start(&mut self, folder: PathBuf) -> Result<String, String> {
        self.check_start()?;
        #[cfg(windows)]
        {
            let id = self
                .next_id
                .checked_add(1)
                .ok_or_else(|| "directory watch ID limit reached".to_owned())?;
            let handle = win::ChangeNotification::open(folder)?;
            self.next_id = id;
            self.handles.insert(id, handle);
            Ok(id.to_string())
        }
        #[cfg(not(windows))]
        {
            let _ = folder;
            unreachable!("check_start rejects unsupported OS")
        }
    }

    pub(crate) fn poll(&mut self, id: &str) -> Result<String, String> {
        #[cfg(windows)]
        {
            let id = parse_id(id)?;
            let watched = self
                .handles
                .get(&id)
                .ok_or_else(|| "unknown directory watch".to_owned())?;
            match watched.poll() {
                Ok(true) => Ok("true".to_owned()),
                Ok(false) => Ok("false".to_owned()),
                Err(err) => {
                    self.handles.remove(&id);
                    Err(err)
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            self.check_start()?;
            unreachable!("check_start rejects unsupported OS")
        }
    }

    pub(crate) fn stop(&mut self, id: &str) -> Result<String, String> {
        #[cfg(windows)]
        {
            if self.handles.remove(&parse_id(id)?).is_none() {
                return Err("unknown directory watch".to_owned());
            }
            Ok("true".to_owned())
        }
        #[cfg(not(windows))]
        {
            let _ = id;
            self.check_start()?;
            unreachable!("check_start rejects unsupported OS")
        }
    }

    pub(crate) fn clear(&mut self) {
        #[cfg(windows)]
        self.handles.clear();
    }
}

#[cfg(any(windows, test))]
fn parse_id(value: &str) -> Result<u64, String> {
    if value.is_empty()
        || value.len() > 20
        || value.starts_with('0')
        || !value.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("invalid directory watch ID".to_owned());
    }
    value
        .parse()
        .map_err(|_| "invalid directory watch ID".to_owned())
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, PathBuf, Prefix};

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const WAIT_OBJECT_0: u32 = 0;
    const WAIT_TIMEOUT: u32 = 258;

    // Direct children only: names, attributes, size, and last-write changes.
    const FILTER: u32 = 0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0010;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FindFirstChangeNotificationW(path: *const u16, subtree: i32, filter: u32) -> Handle;
        fn FindNextChangeNotification(handle: Handle) -> i32;
        fn FindCloseChangeNotification(handle: Handle) -> i32;
        fn GetDriveTypeW(root: *const u16) -> u32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    }

    pub(super) struct ChangeNotification(Handle);

    impl ChangeNotification {
        pub(super) fn open(folder: PathBuf) -> Result<Self, String> {
            // Resolve picker output before testing the drive: a reparse point
            // picked on a local volume must not traverse into a UNC share.
            // Reject syntactic UNC first so we do not probe it for metadata.
            if drive_letter(&folder).is_none() {
                return Err("choose a local drive directory".to_owned());
            }
            require_local_drive(&folder)?;
            let folder = folder
                .canonicalize()
                .map_err(|_| "unable to resolve the selected directory".to_owned())?;
            require_local_drive(&folder)?;
            let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
            if wide[..wide.len() - 1].contains(&0) {
                return Err("invalid directory name".to_owned());
            }
            // SAFETY: wide is a live NUL-terminated UTF-16 path; the returned
            // handle is owned by this object if it is not INVALID_HANDLE_VALUE.
            let handle = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 0, FILTER) };
            if handle == INVALID_HANDLE_VALUE || handle.is_null() {
                return Err("unable to watch the selected directory".to_owned());
            }
            Ok(Self(handle))
        }

        pub(super) fn poll(&self) -> Result<bool, String> {
            // SAFETY: self owns this open handle. A zero timeout never blocks.
            match unsafe { WaitForSingleObject(self.0, 0) } {
                WAIT_OBJECT_0 => {
                    // SAFETY: self owns this open, signaled change handle.
                    if unsafe { FindNextChangeNotification(self.0) } == 0 {
                        Err("directory watch ended; reselect the folder".to_owned())
                    } else {
                        Ok(true)
                    }
                }
                WAIT_TIMEOUT => Ok(false),
                _ => Err("directory watch ended; reselect the folder".to_owned()),
            }
        }
    }

    impl Drop for ChangeNotification {
        fn drop(&mut self) {
            // SAFETY: this is the sole owner of the change-notification handle.
            unsafe { FindCloseChangeNotification(self.0) };
        }
    }

    fn drive_letter(folder: &std::path::Path) -> Option<u8> {
        if !folder.is_absolute() {
            return None;
        }
        match folder.components().next()? {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
                _ => None,
            },
            _ => None,
        }
    }

    fn require_local_drive(folder: &std::path::Path) -> Result<(), String> {
        let letter =
            drive_letter(folder).ok_or_else(|| "choose a local drive directory".to_owned())?;
        let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: root is a NUL-terminated drive root.
        match unsafe { GetDriveTypeW(root.as_ptr()) } {
            DRIVE_FIXED | DRIVE_REMOVABLE => Ok(()),
            _ => Err("choose a local drive directory".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_bounded_decimal_watch_ids() {
        assert_eq!(parse_id("42"), Ok(42));
        assert_eq!(parse_id("18446744073709551615"), Ok(u64::MAX));
        for bad in [
            "",
            "0",
            "01",
            " 1",
            "1\n",
            "+1",
            "１",
            "18446744073709551616",
        ] {
            assert!(parse_id(bad).is_err());
        }
    }

    #[cfg(windows)]
    #[test]
    fn win32_watch_limit_and_revocation() {
        let folder = std::env::temp_dir();
        let mut watches = DirectoryWatches::default();
        let ids: Vec<_> = (0..MAX_WATCHES)
            .map(|_| watches.start(folder.clone()).unwrap())
            .collect();
        assert!(watches.start(folder.clone()).is_err());
        assert!(watches.poll(&ids[0]).is_ok());
        assert!(watches.stop(&ids[0]).is_ok());
        assert!(watches.poll(&ids[0]).is_err());
        let next = watches.start(folder.clone()).unwrap();
        assert!(!ids.contains(&next));
        watches.clear();
        assert!(watches.poll(&next).is_err());
        assert_ne!(watches.start(folder).unwrap(), next);
    }

    #[cfg(not(windows))]
    #[test]
    fn unsupported_platform_rejects_all_operations() {
        let mut watches = DirectoryWatches::default();
        assert!(watches.check_start().is_err());
        assert!(watches.start(PathBuf::from("/tmp")).is_err());
        assert!(watches.poll("1").is_err());
        assert!(watches.stop("1").is_err());
        watches.clear();
    }
}
