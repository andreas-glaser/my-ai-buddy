//! Files only the user may read (0600 in a 0700 directory), written so a crash
//! never leaves a half-written file. History and stats live in these.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

// Reuse(files, privacy): open a file readable by the user only
pub fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

// Reuse(files, privacy): create a file's directory readable by the user only
pub fn ensure_dir(path: &Path) -> Result<(), String> {
    let Some(dir) = path.parent() else {
        return Ok(());
    };
    fs::create_dir_all(dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Could not protect {}: {e}", dir.display()))?;
    }
    Ok(())
}

// Reuse(files, privacy): replace a private file's contents atomically
/// Writes `contents` to a temporary sibling, syncs it, and renames it over
/// `path`. Errors name `what` ("the history").
pub fn write_atomically(path: &Path, contents: &[u8], what: &str) -> Result<(), String> {
    ensure_dir(path)?;
    let mut temp_name = path.file_name().unwrap_or_default().to_os_string();
    temp_name.push(".tmp");
    let temp = path.with_file_name(temp_name);
    let fail = |e: std::io::Error| format!("Could not write {what}: {e}");
    let mut file = options()
        .write(true)
        .truncate(true)
        .open(&temp)
        .map_err(fail)?;
    file.write_all(contents).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    fs::rename(&temp, path).map_err(fail)
}
