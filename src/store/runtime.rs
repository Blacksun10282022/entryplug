//! File publication for ephemeral conversation and telemetry metadata.
//! Locked readers see a consistent generation even when several clients
//! finish a write together. No lock files are opened in source directories.
use std::{io,path::Path};

// Cross-process single writer. The OS releases the lock even on an interrupted hook.
pub fn state_lock(dir: &Path, name: &str) -> io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join(name))?;
    file.lock()?; Ok(file)
}
// Caller holds the associated lock. Publish a complete sibling file or leave the old state intact.
pub fn publish(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}-{}.tmp",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
    let mut out = std::fs::File::create_new(&tmp)?;
    let res = serde_json::to_writer(&mut out,value).map_err(io::Error::other).and_then(|_| out.sync_all());
    drop(out);
    res.and_then(|_| std::fs::rename(&tmp,path)).inspect_err(|_| { let _ = std::fs::remove_file(tmp); })
}
