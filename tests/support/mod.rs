use std::path::PathBuf;

/// Give synthetic session metadata the same project spelling as the CLI.
/// TEMP can use an 8.3 alias on Windows or a symlink such as /var on macOS.
/// Only the fixture parent is resolved, so links created by a test stay intact.
fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir()
        .canonicalize()
        .expect("resolve the temporary directory for project fixtures");
    #[cfg(windows)]
    if let Some(path) = dir.to_str() {
        // Keep the path usable by Git and shell tools as well as Rust.
        if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = path.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    dir
}

/// Reserve the directory atomically. macOS can return the same timestamp to
/// parallel tests, and a reused process ID may still have a previous fixture.
pub fn workspace(label: &str) -> PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let parent = temp_dir();
    let pid = std::process::id();
    loop {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!("{label}-{pid}-{seq}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("cannot create temporary project at {}: {e}", dir.display()),
        }
    }
}
