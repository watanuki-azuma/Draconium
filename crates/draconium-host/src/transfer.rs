//! Native-to-native transfer of a selected local file without renderer IPC.
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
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

fn open_source(path: &Path) -> io::Result<File> {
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
        // FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL.
        options.custom_flags(0x00200000 | 0x00100000);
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
    options.open(path)
}

/// Stream an approved source to an approved destination. The final path is
/// created only after a full copy and is never opened for writing.
pub(crate) fn copy_new_file(source: &Path, destination: &Path) -> io::Result<()> {
    let source = open_source(source)?;
    let metadata = source.metadata()?;
    if !is_local_regular(&metadata) || metadata.len() > MAX_TRANSFER_BYTES {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Source must be a supported regular file no larger than 64 GiB",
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
    // Copy at most the observed file length plus one byte to detect growth.
    // io::copy streams with bounded memory and may use native copy acceleration.
    let bytes = io::copy(&mut source.take(metadata.len() + 1), &mut output)?;
    if bytes != metadata.len() {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "Source changed length during transfer",
        ));
    }
    output.sync_all()?;
    drop(output);
    // Unlike rename, hard_link fails when the destination exists. Never fall
    // back to an overwrite or publish an incomplete output.
    fs::hard_link(&stage.0, destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_without_overwriting_and_cleans_up_staging() {
        let base = std::env::temp_dir();
        let dir = base.join(format!(
            "draconium-transfer-test-{}-{}",
            std::process::id(),
            NEXT_STAGE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let src = dir.join("source.bin");
        let dst = dir.join("destination.bin");
        fs::write(&src, vec![23; 1024 * 1024 + 1]).unwrap();

        copy_new_file(&src, &dst).unwrap();
        assert_eq!(fs::read(&src).unwrap(), fs::read(&dst).unwrap());
        fs::write(&src, b"new data").unwrap();
        assert_eq!(
            copy_new_file(&src, &dst).unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::metadata(&dst).unwrap().len(), 1024 * 1024 + 1);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }
}
