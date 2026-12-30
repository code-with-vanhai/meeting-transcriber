use std::{
    fs::{self, File},
    io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub(super) fn replace(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    // Keep the temporary file on the destination volume so rename can replace
    // the destination in one operation, without first deleting or truncating it.
    let (tmp, mut file) = loop {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(
            ".meeting-transcriber-{}-{id}.tmp",
            std::process::id()
        ));
        match File::create_new(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let result = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn incomplete_overwrite_leaves_previous_export_intact() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("omb-engineer-export-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("existing.txt");
        let result = (|| -> io::Result<_> {
            fs::write(&path, b"previous export")?;
            let failed = replace(&path, |file| {
                file.write_all(b"partial replacement")?;
                Err(io::Error::other("injected write failure"))
            });
            let preserved = fs::read(&path)?;
            let entries = fs::read_dir(&dir)?.collect::<io::Result<Vec<_>>>()?;
            replace(&path, |file| file.write_all(b"new export"))?;
            Ok((failed, preserved, entries.len(), fs::read(&path)?))
        })();
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        let (failed, preserved, files_after_failure, replacement) = result?;
        assert_eq!(
            failed.err().map(|err| err.to_string()).as_deref(),
            Some("injected write failure")
        );
        assert_eq!(preserved, b"previous export");
        assert_eq!(files_after_failure, 1);
        assert_eq!(replacement, b"new export");
        Ok(())
    }
}
