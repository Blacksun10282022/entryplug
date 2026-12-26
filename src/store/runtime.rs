//! File publication for ephemeral conversation and telemetry metadata.
//! Locked readers see a consistent generation even when several clients
//! finish a write together. No lock files are opened in source directories.
use std::{io::{self,Write},path::Path};

// Cross-process single writer. The OS releases the lock even on an interrupted hook.
pub fn state_lock(dir: &Path, name: &str) -> io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    let file = std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.join(name))?;
    file.lock()?; Ok(file)
}
// Caller holds the associated lock. Publish a complete sibling file or leave the old state intact.
pub fn publish(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    publish_with(path,true,||Ok(()),|out|serde_json::to_writer(out,value).map_err(io::Error::other))
}
pub fn publish_bytes(path:&Path, bytes:&[u8]) -> io::Result<()> {
    publish_if(path,bytes,true,||Ok(()))
}
pub fn publish_if(path:&Path, bytes:&[u8], overwrite:bool, verify:impl FnOnce()->io::Result<()>) -> io::Result<()> {
    if let Some(parent)=path.parent() {std::fs::create_dir_all(parent)?;}
    publish_with(path,overwrite,verify,|out|out.write_all(bytes))
}
fn publish_with(path:&Path, overwrite:bool, verify:impl FnOnce()->io::Result<()>, write:impl FnOnce(&mut std::fs::File)->io::Result<()>) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}-{}.tmp",std::process::id(),chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()));
    let mut out = std::fs::File::create_new(&tmp)?;
    let res=(|| {
        write(&mut out)?;
        if overwrite && path.try_exists()? {out.set_permissions(path.metadata()?.permissions())?;}
        out.sync_all()?;
        drop(out);
        verify()?;
        if overwrite {std::fs::rename(&tmp,path)} else {std::fs::hard_link(&tmp,path)}
    })();
    if !overwrite || res.is_err() {let _=std::fs::remove_file(tmp);}
    res
}
