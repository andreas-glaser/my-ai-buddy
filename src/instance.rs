//! Single instance: the first process listens on a Unix socket; a second launch
//! asks it to show Settings and exits.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::engine::{Shared, UiRequest};

const SHOW: &str = "show";

pub enum Instance {
    /// This process is the first; keep the listener and the lock alive.
    First(UnixListener, Lock),
    /// Another instance was told to show Settings.
    AlreadyRunning,
}

/// Holds the exclusive lock on the lock file; released when the process exits.
pub struct Lock {
    _file: File,
}

/// macOS limits Unix domain socket paths (`sun_path`) to 104 bytes; keep a
/// comfortable margin below that when choosing a fallback temp path.
const MAX_SOCKET_PATH_BYTES: usize = 96;

fn runtime_file_in(
    xdg_runtime_dir: Option<PathBuf>,
    temp_dir: &std::path::Path,
    user: Option<&str>,
    name: &str,
    fallback_ext: &str,
) -> PathBuf {
    if let Some(dir) = xdg_runtime_dir {
        return dir.join(name);
    }
    // On macOS, `$TMPDIR` (`/var/folders/.../T/`) is already a private per-user
    // directory, so appending the username is unnecessary and risks exceeding
    // the 104-byte `sun_path` limit.
    if cfg!(target_os = "macos") && temp_dir != std::path::Path::new("/tmp") {
        let plain = temp_dir.join(name);
        if plain.as_os_str().len() <= MAX_SOCKET_PATH_BYTES {
            return plain;
        }
    }
    let user = user.filter(|u| !u.is_empty()).unwrap_or("user");
    let candidate = temp_dir.join(format!("my-ai-buddy-{user}.{fallback_ext}"));
    if candidate.as_os_str().len() <= MAX_SOCKET_PATH_BYTES {
        candidate
    } else {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for b in user.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        temp_dir.join(format!("mab-{hash:08x}.{fallback_ext}"))
    }
}

fn runtime_file(name: &str, fallback_user_suffix: &str) -> PathBuf {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let user = std::env::var("USER").ok();
    runtime_file_in(
        xdg,
        &std::env::temp_dir(),
        user.as_deref(),
        name,
        fallback_user_suffix,
    )
}

fn socket_path() -> PathBuf {
    runtime_file("my-ai-buddy.sock", "sock")
}

fn lock_path() -> PathBuf {
    runtime_file("my-ai-buddy.lock", "lock")
}

fn notify_running(path: &PathBuf) -> bool {
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(format!("{SHOW}\n").as_bytes()).is_ok()
}

/// How long a launch that lost the lock waits for the winner's socket.
const WINNER_GRACE: Duration = Duration::from_secs(3);

pub fn acquire() -> Result<Instance, String> {
    acquire_at(&lock_path(), &socket_path())
}

/// Exactly one caller gets `First`: the one that wins an exclusive lock on the
/// lock file. Only the lock holder may remove a leftover socket and bind, so two
/// simultaneous launches cannot both start.
fn acquire_at(lock: &PathBuf, socket: &PathBuf) -> Result<Instance, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(lock)
        .map_err(|e| format!("Could not open {}: {e}", lock.display()))?;
    match file.try_lock() {
        Ok(()) => {
            let _ = std::fs::remove_file(socket);
            let listener = UnixListener::bind(socket)
                .map_err(|e| format!("Could not create {}: {e}", socket.display()))?;
            let _ = std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600));
            Ok(Instance::First(listener, Lock { _file: file }))
        }
        Err(TryLockError::WouldBlock) => {
            let deadline = Instant::now() + WINNER_GRACE;
            while Instant::now() < deadline {
                if notify_running(socket) {
                    return Ok(Instance::AlreadyRunning);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(format!(
                "Another instance holds the lock but {} does not answer",
                socket.display()
            ))
        }
        Err(TryLockError::Error(e)) => Err(format!("Could not lock {}: {e}", lock.display())),
    }
}

/// Serves "show Settings" requests from later launches.
pub fn serve(listener: UnixListener, shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                let mut line = String::new();
                if BufReader::new(stream).read_line(&mut line).is_ok() && line.trim() == SHOW {
                    shared.request_ui(UiRequest::ShowSettings);
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("single-instance listener not started: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_socket(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mab-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("s.sock")
    }

    #[test]
    fn a_listener_receives_the_show_request() {
        let path = temp_socket("show");
        let listener = UnixListener::bind(&path).expect("bind");
        let shared = Shared::new();
        serve(listener, Arc::clone(&shared));
        assert!(notify_running(&path));
        for _ in 0..50 {
            if !shared.take_ui_requests().is_empty() {
                let _ = std::fs::remove_file(&path);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the show request never arrived");
    }

    #[test]
    fn a_stale_socket_file_is_not_a_running_instance() {
        let path = temp_socket("stale");
        drop(UnixListener::bind(&path).expect("bind")); // leaves the file behind
        assert!(path.exists());
        assert!(!notify_running(&path));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn simultaneous_launches_start_exactly_one_instance() {
        let socket = temp_socket("race");
        let lock = socket.with_file_name("s.lock");
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (socket, lock) = (socket.clone(), lock.clone());
                std::thread::spawn(move || acquire_at(&lock, &socket))
            })
            .collect();
        let results: Vec<_> = handles
            .into_iter()
            .map(|h| h.join().expect("thread").expect("acquire"))
            .collect();
        let first = results
            .iter()
            .filter(|r| matches!(r, Instance::First(..)))
            .count();
        assert_eq!(first, 1);
        assert_eq!(results.len() - first, 7);
    }

    #[test]
    fn a_stale_socket_does_not_block_the_lock_holder() {
        let socket = temp_socket("leftover");
        let lock = socket.with_file_name("s.lock");
        drop(UnixListener::bind(&socket).expect("bind")); // a crashed run's leftover
        let result = acquire_at(&lock, &socket).expect("acquire");
        assert!(matches!(result, Instance::First(..)));
        assert!(notify_running(&socket));
    }

    #[test]
    fn runtime_socket_path_stays_within_unix_sun_path_limit() {
        let long_tmp = PathBuf::from("/var/folders/ab/0123456789abcdefghijklmnopqrstuvwxyz/T");
        let long_user = "very-long-macos-account-username-that-would-overflow-sun-path";
        let path = runtime_file_in(None, &long_tmp, Some(long_user), "my-ai-buddy.sock", "sock");
        assert!(
            path.as_os_str().len() <= MAX_SOCKET_PATH_BYTES,
            "path too long ({} bytes): {}",
            path.as_os_str().len(),
            path.display()
        );
    }
}
