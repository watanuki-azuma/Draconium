// SPDX-License-Identifier: MPL-2.0

#[path = "transfer.rs"]
mod transfer;

use std::{cell::Cell, io, path::PathBuf, time::Instant};

#[cfg(windows)]
fn peak_working_set() -> io::Result<usize> {
    use std::ffi::c_void;
    #[repr(C)]
    struct Counters {
        size: u32,
        faults: u32,
        peak_working_set: usize,
        working_set: usize,
        peak_paged_pool: usize,
        paged_pool: usize,
        peak_nonpaged_pool: usize,
        nonpaged_pool: usize,
        pagefile: usize,
        peak_pagefile: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn K32GetProcessMemoryInfo(process: *mut c_void, info: *mut Counters, size: u32) -> i32;
    }
    let mut counters: Counters = unsafe { std::mem::zeroed() };
    counters.size = size_of::<Counters>() as u32;
    if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters.peak_working_set)
}

#[cfg(not(windows))]
fn peak_working_set() -> io::Result<usize> {
    Ok(0) // No metric on the Linux correctness smoke.
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next().ok_or("missing mode")?;
    let source = PathBuf::from(args.next().ok_or("missing source")?);
    let destination = PathBuf::from(args.next().ok_or("missing destination")?);
    let limit = args.next().and_then(|n| n.to_str()?.parse::<u64>().ok());
    let checks = Cell::new(0u64);
    let handle = transfer::open_source(&source)?;
    let start = Instant::now();
    let result = transfer::copy_new_file(handle, &destination, || {
        checks.set(checks.get() + 1);
        limit.is_none_or(|n| checks.get() <= n + 1)
    });
    let elapsed = start.elapsed().as_secs_f64();
    match mode.to_str() {
        Some("copy") if limit.is_none() => result?,
        Some("cancel") if limit.is_some() => {
            let err = result.expect_err("cancellation did not occur");
            if err.kind() != io::ErrorKind::Other
                || err.to_string() != "Transfer authorization expired"
                || checks.get() != limit.unwrap() + 2
            {
                return Err(format!("unexpected cancellation error: {err}").into());
            }
        }
        Some("collision") if limit.is_none() => {
            let err = result.expect_err("copy unexpectedly replaced the existing file");
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err.into());
            }
        }
        _ => return Err("invalid mode or chunk limit".into()),
    }
    let peak = peak_working_set()?;
    println!(
        "{{\"seconds\":{elapsed:.9},\"peak_working_set_bytes\":{peak},\"authorization_checks\":{}}}",
        checks.get()
    );
    Ok(())
}
