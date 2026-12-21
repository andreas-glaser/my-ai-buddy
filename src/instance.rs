//! Single instance: the first process listens on a local socket (a Unix domain
//! socket on Unix, a nonce-authenticated loopback TCP listener on Windows); a
//! second launch asks it to show Settings and exits.

use std::fs::{File, OpenOptions, TryLockError};
#[cfg(target_os = "windows")]
use std::io::Read;
use std::io::{BufRead, BufReader, Write};
#[cfg(target_os = "windows")]
use std::net::{SocketAddr, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(target_os = "windows")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::engine::{Shared, UiRequest};

const SHOW: &str = "show";

#[cfg(unix)]
pub type Listener = UnixListener;
#[cfg(target_os = "windows")]
pub type Listener = TcpListener;

pub enum Instance {
    /// This process is the first; keep the listener and the lock alive.
    First(Listener, Lock),
    /// Another instance was told to show Settings.
    AlreadyRunning,
}

/// Holds the exclusive lock on the lock file; released when the process exits.
pub struct Lock {
    _file: File,
    #[cfg(target_os = "windows")]
    addr_path: PathBuf,
}

#[cfg(target_os = "windows")]
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.addr_path);
    }
}

/// How long a launch that lost the lock waits for the winner's socket.
const WINNER_GRACE: Duration = Duration::from_secs(3);

/// macOS limits Unix domain socket paths (`sun_path`) to 104 bytes; keep a
/// comfortable margin below that when choosing a fallback temp path.
#[cfg(unix)]
const MAX_SOCKET_PATH_BYTES: usize = 96;

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(unix)]
fn socket_path() -> PathBuf {
    runtime_file("my-ai-buddy.sock", "sock")
}

#[cfg(unix)]
fn lock_path() -> PathBuf {
    runtime_file("my-ai-buddy.lock", "lock")
}

#[cfg(unix)]
fn notify_running(path: &PathBuf) -> bool {
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream.write_all(format!("{SHOW}\n").as_bytes()).is_ok()
}

#[cfg(unix)]
pub fn acquire() -> Result<Instance, String> {
    acquire_at(&lock_path(), &socket_path())
}

/// Exactly one caller gets `First`: the one that wins an exclusive lock on the
/// lock file. Only the lock holder may remove a leftover socket and bind, so two
/// simultaneous launches cannot both start.
#[cfg(unix)]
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
#[cfg(unix)]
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

#[cfg(any(target_os = "windows", test))]
const NONCE_HEX_LEN: usize = 32;
#[cfg(any(target_os = "windows", test))]
const MAX_REQUEST_BYTES: u64 = 256;

#[cfg(any(target_os = "windows", test))]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[cfg(any(target_os = "windows", test))]
fn generate_nonce(port: u16) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let nanos_lo = nanos as u64;
    let nanos_hi = (nanos >> 64) as u64;
    let pid = u64::from(std::process::id());
    let stack = (&port as *const u16) as usize as u64;
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    for word in [nanos_lo, nanos_hi, pid, u64::from(port), stack, seq] {
        h1 ^= splitmix64(word);
        h1 = h1.wrapping_mul(0x0100_0000_01b3);
    }
    let h2 = splitmix64(h1 ^ stack.rotate_left(17) ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let h1 = splitmix64(h1 ^ nanos_lo);
    format!("{h1:016x}{h2:016x}")
}

#[cfg(any(target_os = "windows", test))]
fn format_addr(port: u16, nonce: &str) -> String {
    format!("{port} {nonce}\n")
}

#[cfg(any(target_os = "windows", test))]
fn parse_addr(contents: &str) -> Option<(u16, String)> {
    let mut parts = contents.split_whitespace();
    let port_str = parts.next()?;
    let nonce = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let port = port_str.parse::<u16>().ok().filter(|&p| p != 0)?;
    if nonce.len() != NONCE_HEX_LEN || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((port, nonce.to_string()))
}

#[cfg(any(target_os = "windows", test))]
fn format_show_request(nonce: &str) -> String {
    format!("{nonce} {SHOW}\n")
}

#[cfg(any(target_os = "windows", test))]
fn parse_show_request(line: &str) -> Option<&str> {
    let mut parts = line.split_whitespace();
    let nonce = parts.next()?;
    let cmd = parts.next()?;
    if parts.next().is_some() || cmd != SHOW {
        return None;
    }
    if nonce.len() != NONCE_HEX_LEN || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(nonce)
}

#[cfg(any(target_os = "windows", test))]
fn is_valid_show_request<R: std::io::Read>(reader: R, expected_nonce: &str) -> bool {
    let mut line = String::new();
    let mut limited = BufReader::new(reader.take(MAX_REQUEST_BYTES));
    if limited.read_line(&mut line).is_err() {
        return false;
    }
    parse_show_request(&line).is_some_and(|nonce| nonce == expected_nonce)
}

#[cfg(target_os = "windows")]
fn expected_nonce_slot() -> &'static Mutex<Option<String>> {
    static NONCE: Mutex<Option<String>> = Mutex::new(None);
    &NONCE
}

#[cfg(target_os = "windows")]
fn windows_runtime_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(local).join("my-ai-buddy");
        if std::fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    std::env::temp_dir()
}

#[cfg(target_os = "windows")]
fn notify_running(addr_path: &Path) -> bool {
    let Ok(contents) = std::fs::read_to_string(addr_path) else {
        return false;
    };
    let Some((port, nonce)) = parse_addr(&contents) else {
        return false;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    stream
        .write_all(format_show_request(&nonce).as_bytes())
        .is_ok()
}

#[cfg(target_os = "windows")]
pub fn acquire() -> Result<Instance, String> {
    let dir = windows_runtime_dir();
    acquire_at(&dir.join("my-ai-buddy.lock"), &dir.join("my-ai-buddy.addr"))
}

/// Exactly one caller gets `First`: the one that wins an exclusive lock on the
/// lock file. Only the lock holder may remove a stale address file and bind.
#[cfg(target_os = "windows")]
fn acquire_at(lock: &Path, addr: &Path) -> Result<Instance, String> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)
        .map_err(|e| format!("Could not open {}: {e}", lock.display()))?;
    match file.try_lock() {
        Ok(()) => {
            let _ = std::fs::remove_file(addr);
            let listener = TcpListener::bind("127.0.0.1:0")
                .map_err(|e| format!("Could not bind local single-instance socket: {e}"))?;
            let port = listener
                .local_addr()
                .map_err(|e| format!("Could not read local single-instance port: {e}"))?
                .port();
            let nonce = generate_nonce(port);
            std::fs::write(addr, format_addr(port, &nonce))
                .map_err(|e| format!("Could not write {}: {e}", addr.display()))?;
            if let Ok(mut slot) = expected_nonce_slot().lock() {
                *slot = Some(nonce);
            }
            Ok(Instance::First(
                listener,
                Lock {
                    _file: file,
                    addr_path: addr.to_path_buf(),
                },
            ))
        }
        Err(TryLockError::WouldBlock) => {
            let deadline = Instant::now() + WINNER_GRACE;
            while Instant::now() < deadline {
                if notify_running(addr) {
                    return Ok(Instance::AlreadyRunning);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(format!(
                "Another instance holds the lock but {} does not answer",
                addr.display()
            ))
        }
        Err(TryLockError::Error(e)) => Err(format!("Could not lock {}: {e}", lock.display())),
    }
}

/// Serves nonce-authenticated "show Settings" requests from later launches.
#[cfg(target_os = "windows")]
pub fn serve(listener: TcpListener, shared: Arc<Shared>) {
    let Some(nonce) = expected_nonce_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
    else {
        log::warn!("single-instance listener not started: missing session nonce");
        return;
    };
    let spawned = std::thread::Builder::new()
        .name("instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                if is_valid_show_request(stream, &nonce) {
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

    #[cfg(unix)]
    fn temp_socket(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mab-test-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("s.sock")
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn a_stale_socket_file_is_not_a_running_instance() {
        let path = temp_socket("stale");
        drop(UnixListener::bind(&path).expect("bind")); // leaves the file behind
        assert!(path.exists());
        assert!(!notify_running(&path));
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn a_stale_socket_does_not_block_the_lock_holder() {
        let socket = temp_socket("leftover");
        let lock = socket.with_file_name("s.lock");
        drop(UnixListener::bind(&socket).expect("bind")); // a crashed run's leftover
        let result = acquire_at(&lock, &socket).expect("acquire");
        assert!(matches!(result, Instance::First(..)));
        assert!(notify_running(&socket));
    }

    #[cfg(unix)]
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

    #[test]
    fn windows_addr_and_request_roundtrip_and_reject_bad_input() {
        let nonce = generate_nonce(49152);
        assert_eq!(nonce.len(), NONCE_HEX_LEN);
        assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(nonce, generate_nonce(49152));

        let addr_file = format_addr(49152, &nonce);
        assert_eq!(parse_addr(&addr_file), Some((49152, nonce.clone())));
        assert_eq!(parse_addr(&format_addr(0, &nonce)), None);
        assert_eq!(parse_addr(&format!("49152 {}", &nonce[..8])), None);
        assert_eq!(parse_addr(&format!("49152 {nonce} extra\n")), None);
        assert_eq!(parse_addr("49152 zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz\n"), None);

        let req = format_show_request(&nonce);
        assert!(is_valid_show_request(req.as_bytes(), &nonce));
        assert!(!is_valid_show_request(
            req.as_bytes(),
            &generate_nonce(49152)
        ));
        assert!(!is_valid_show_request(
            format!("{nonce} quit\n").as_bytes(),
            &nonce
        ));
        assert!(!is_valid_show_request(
            format!("{nonce} show extra\n").as_bytes(),
            &nonce
        ));
        assert!(!is_valid_show_request(b"show\n".as_slice(), &nonce));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_loopback_instance_receives_show_request() {
        let dir = std::env::temp_dir().join(format!("mab-win-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let lock = dir.join("test.lock");
        let addr = dir.join("test.addr");
        let Instance::First(listener, _guard) = acquire_at(&lock, &addr).expect("acquire") else {
            panic!("expected first instance");
        };
        let shared = Shared::new();
        serve(listener, Arc::clone(&shared));
        assert!(notify_running(&addr));
        for _ in 0..50 {
            if !shared.take_ui_requests().is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the show request never arrived");
    }
}
