//! Native-to-native transfer of a selected local file without renderer IPC.
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_TRANSFER_BYTES: u64 = 64 * 1024 * 1024 * 1024;
static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);

struct StagedFile(PathBuf);

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stage_in(parent: &Path) -> io::Result<(StagedFile, File)> {
    for _ in 0..32 {
        let id = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(
            ".draconium-transfer-{}-{id}.part",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((StagedFile(path), file)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        ErrorKind::AlreadyExists,
        "No temporary copy slot available",
    ))
}

fn is_local_regular(metadata: &Metadata) -> bool {
    if !metadata.is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Reparse point, offline, recall-on-open, and recall-on-data-access.
        if metadata.file_attributes() & (0x400 | 0x1000 | 0x40000 | 0x400000) != 0 {
            return false;
        }
    }
    true
}

pub(crate) struct TransferSource {
    file: File,
    size: u64,
}

pub(crate) fn open_source(path: &Path) -> io::Result<TransferSource> {
    if !is_local_regular(&fs::symlink_metadata(path)?) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Source is not a supported regular file",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL | FILE_FLAG_SEQUENTIAL_SCAN.
        options.custom_flags(0x00200000 | 0x00100000 | 0x08000000);
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW | O_NONBLOCK (avoid waiting on a replacement FIFO).
        options.custom_flags(0x20000 | 0x800);
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(0x100 | 0x4); // O_NOFOLLOW | O_NONBLOCK
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !is_local_regular(&metadata) || metadata.len() > MAX_TRANSFER_BYTES {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Source must be a supported regular file no larger than 64 GiB",
        ));
    }
    Ok(TransferSource {
        file,
        size: metadata.len(),
    })
}

/// Stream an approved source to an approved destination. The final path is
/// created only after a full copy and is never opened for writing.
pub(crate) fn copy_new_file(
    source: TransferSource,
    destination: &Path,
    is_current_document: impl Fn() -> bool,
) -> io::Result<()> {
    let check_document = || {
        if is_current_document() {
            Ok(())
        } else {
            Err(io::Error::other("Transfer authorization expired"))
        }
    };
    check_document()?;
    if destination.file_name().is_none() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Invalid save destination",
        ));
    }
    let parent = destination
        .parent()
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "Invalid save destination"))?;
    match fs::symlink_metadata(destination) {
        Ok(_) => {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "Destination already exists",
            ));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }

    let (stage, mut output) = stage_in(parent)?;
    let mut source_file = source.file.take(source.size + 1);
    let mut buffer = vec![0u8; 64 * 1024];
    let mut bytes = 0;
    loop {
        check_document()?;
        let read = source_file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        bytes += read as u64;
    }
    if bytes != source.size {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "Source changed length during transfer",
        ));
    }
    output.sync_all()?;
    drop(output);
    check_document()?;
    // Unlike rename, hard_link fails when the destination exists. Never fall
    // back to an overwrite or publish an incomplete output.
    fs::hard_link(&stage.0, destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn test_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "draconium-transfer-test-{}-{}",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn copies_without_overwriting_and_cleans_up_staging() {
        let dir = test_dir();
        let src = dir.join("source.bin");
        let dst = dir.join("destination.bin");
        fs::write(&src, vec![23; 1024 * 1024 + 1]).unwrap();

        copy_new_file(open_source(&src).unwrap(), &dst, || true).unwrap();
        assert_eq!(fs::read(&src).unwrap(), fs::read(&dst).unwrap());
        fs::write(&src, b"new data").unwrap();
        assert_eq!(
            copy_new_file(open_source(&src).unwrap(), &dst, || true)
                .unwrap_err()
                .kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::metadata(&dst).unwrap().len(), 1024 * 1024 + 1);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn revoked_and_changed_sources_do_not_publish_a_file() {
        let dir = test_dir();
        let src = dir.join("source.bin");
        let dst = dir.join("destination.bin");
        fs::write(&src, vec![23; 64 * 1024 + 1]).unwrap();

        let checks = Cell::new(0);
        let revoked = copy_new_file(open_source(&src).unwrap(), &dst, || {
            checks.set(checks.get() + 1);
            checks.get() <= 2
        });
        assert_eq!(checks.get(), 3);
        assert!(revoked.is_err());
        assert!(!dst.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        let handle = open_source(&src).unwrap();
        OpenOptions::new()
            .append(true)
            .open(&src)
            .unwrap()
            .write_all(b"x")
            .unwrap();
        assert_eq!(
            copy_new_file(handle, &dst, || true).unwrap_err().kind(),
            ErrorKind::InvalidData
        );
        assert!(!dst.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn opens_regular_file_and_keeps_that_handle() {
        let dir = test_dir();
        let src = dir.join("source.bin");
        let old = dir.join("old.bin");
        let dst = dir.join("destination.bin");
        let link = dir.join("link.bin");
        fs::write(&src, b"original").unwrap();
        std::os::unix::fs::symlink(&src, &link).unwrap();
        assert!(open_source(&link).is_err());
        assert!(open_source(&dir).is_err());
        let handle = open_source(&src).unwrap();
        fs::rename(&src, &old).unwrap();
        fs::write(&src, b"replaced").unwrap();
        copy_new_file(handle, &dst, || true).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"original");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn source_size_limit_accepts_exactly_64_gib() {
        let dir = test_dir();
        let src = dir.join("sparse.bin");
        let file = File::create(&src).unwrap();
        for size in [MAX_TRANSFER_BYTES - 1, MAX_TRANSFER_BYTES] {
            file.set_len(size).unwrap();
            assert_eq!(open_source(&src).unwrap().size, size);
        }
        file.set_len(MAX_TRANSFER_BYTES + 1).unwrap();
        assert!(matches!(open_source(&src), Err(error) if error.kind() == ErrorKind::InvalidInput));
        fs::remove_dir_all(dir).unwrap();
    }
}
