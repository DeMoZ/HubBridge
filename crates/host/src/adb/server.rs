//! The adb server. adb starts it by itself inside whichever program runs the first command,
//! and on macOS a server started that way by HubBridge.app counts as part of the app for the
//! Local Network permission: it loses ADB over Wi-Fi when the app quits. So on macOS, when no
//! server runs, it is started "disclaimed", as a process responsible for itself (the way
//! UniversalKM does it, and terminals with the programs they run). A running server is never
//! stopped: other programs share it.

use std::path::Path;
use std::time::Duration;

/// adb's own default.
const DEFAULT_SERVER_PORT: u16 = 5037;
const PROBE_TIMEOUT: Duration = Duration::from_millis(300);

/// The port of the server adb talks to: `$ANDROID_ADB_SERVER_PORT`, else 5037.
fn server_port(var: Option<&str>) -> u16 {
    var.and_then(|v| v.trim().parse().ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_SERVER_PORT)
}

async fn listens(port: u16) -> bool {
    let connect = tokio::net::TcpStream::connect(("127.0.0.1", port));
    matches!(tokio::time::timeout(PROBE_TIMEOUT, connect).await, Ok(Ok(_)))
}

/// Make sure a server runs before an adb command would start one itself. On Windows that
/// implicit start is fine and stays.
pub(super) async fn ensure_server(adb: &Path) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let port = server_port(std::env::var("ANDROID_ADB_SERVER_PORT").ok().as_deref());
    start_unless_listening(port, || start(adb)).await;
}

/// Looked for before every command: a server remembered as running could have been stopped
/// since, and the command would then start one itself, as part of this program.
async fn start_unless_listening<F: Future<Output = ()>>(port: u16, start: impl FnOnce() -> F) {
    // One at a time: several commands at once must not start several servers.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    if !listens(port).await {
        // If it does not come up, the command that follows reports what is wrong.
        start().await;
    }
}

#[cfg(not(target_os = "macos"))]
async fn start(_adb: &Path) {}

/// `adb start-server`, disclaimed. The port comes from the environment, as for every command.
#[cfg(target_os = "macos")]
async fn start(adb: &Path) {
    let adb = adb.to_path_buf();
    let ran = tokio::task::spawn_blocking(move || disclaimed::run(&adb, &["start-server"], disclaimed::LIMIT)).await;
    match ran {
        Ok(Ok(0)) => {}
        Ok(Ok(status)) => tracing::warn!("adb start-server ended with {status}"),
        Ok(Err(e)) => tracing::warn!("adb start-server: {e}"),
        Err(e) => tracing::warn!("adb start-server: {e}"),
    }
}

#[cfg(target_os = "macos")]
mod disclaimed {
    use std::ffi::{CString, c_char, c_int};
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::time::{Duration, Instant};

    pub(super) const LIMIT: Duration = Duration::from_secs(10);

    type SetDisclaim = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, c_int) -> c_int;

    /// The call terminals use so that macOS asks about a program's own privacy permissions
    /// instead of theirs. It is not in the SDK headers, so it is looked up at run time.
    pub(super) fn set_disclaim() -> Option<SetDisclaim> {
        // SAFETY: a lookup by a NUL-terminated name.
        let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"responsibility_spawnattrs_setdisclaim".as_ptr()) };
        // SAFETY: the symbol, when there, is that function, of this signature.
        (!symbol.is_null()).then(|| unsafe { std::mem::transmute::<*mut libc::c_void, SetDisclaim>(symbol) })
    }

    fn checked(code: c_int) -> io::Result<()> {
        match code {
            0 => Ok(()),
            code => Err(io::Error::from_raw_os_error(code)),
        }
    }

    /// A server outlives this program, so it must take nothing of it along: only the three
    /// standard streams are open in the child, every signal is back to its default (Rust
    /// ignores SIGPIPE, and an ignored signal is inherited) and none is blocked.
    ///
    /// # Safety
    /// `attributes` was initialised by `posix_spawnattr_init`.
    unsafe fn inherit_nothing(attributes: &mut libc::posix_spawnattr_t) -> io::Result<()> {
        let flags = libc::POSIX_SPAWN_CLOEXEC_DEFAULT | libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK;
        // SAFETY: the sets are initialised before they are read, and the attributes are
        // initialised (the caller's promise).
        unsafe {
            let mut all: libc::sigset_t = std::mem::zeroed();
            let mut none: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            libc::sigemptyset(&mut none);
            checked(libc::posix_spawnattr_setsigdefault(attributes, &all))?;
            checked(libc::posix_spawnattr_setsigmask(attributes, &none))?;
            checked(libc::posix_spawnattr_setflags(attributes, flags as libc::c_short))
        }
    }

    /// Run a program as a process responsible for itself (a plain spawn where macOS lacks
    /// the call), with no standard streams and nothing else inherited. Returns its exit
    /// status; past `limit` it is killed. Blocks.
    pub(super) fn run(program: &Path, args: &[&str], limit: Duration) -> io::Result<i32> {
        let nul = |e: std::ffi::NulError| io::Error::new(io::ErrorKind::InvalidInput, e);
        let program = CString::new(program.as_os_str().as_bytes()).map_err(nul)?;
        let args: Vec<CString> = args
            .iter()
            .map(|a| CString::new(*a))
            .collect::<Result<_, _>>()
            .map_err(nul)?;
        let mut argv: Vec<*mut c_char> = std::iter::once(&program)
            .chain(&args)
            .map(|a| a.as_ptr().cast_mut())
            .collect();
        argv.push(std::ptr::null_mut());

        let mut pid: libc::pid_t = 0;
        // SAFETY: the attributes and file actions are initialised before use and destroyed
        // once; `argv` is NULL-terminated and, with the strings it points to, outlives the
        // call; the environment is this process's own.
        let spawned = unsafe {
            let mut attributes: libc::posix_spawnattr_t = std::mem::zeroed();
            checked(libc::posix_spawnattr_init(&mut attributes))?;
            let mut actions: libc::posix_spawn_file_actions_t = std::mem::zeroed();
            if let Err(e) = checked(libc::posix_spawn_file_actions_init(&mut actions)) {
                libc::posix_spawnattr_destroy(&mut attributes);
                return Err(e);
            }
            if let Err(e) = inherit_nothing(&mut attributes) {
                libc::posix_spawn_file_actions_destroy(&mut actions);
                libc::posix_spawnattr_destroy(&mut attributes);
                return Err(e);
            }
            if let Some(disclaim) = set_disclaim() {
                disclaim(&mut attributes, 1);
            }
            for (fd, mode) in [(0, libc::O_RDONLY), (1, libc::O_WRONLY), (2, libc::O_WRONLY)] {
                libc::posix_spawn_file_actions_addopen(&mut actions, fd, c"/dev/null".as_ptr(), mode, 0);
            }
            let code = libc::posix_spawn(
                &mut pid,
                program.as_ptr(),
                &actions,
                &attributes,
                argv.as_ptr(),
                *libc::_NSGetEnviron(),
            );
            libc::posix_spawn_file_actions_destroy(&mut actions);
            libc::posix_spawnattr_destroy(&mut attributes);
            checked(code)
        };
        spawned?;

        let deadline = Instant::now() + limit;
        let mut status = 0;
        loop {
            // SAFETY: waits for the child spawned above, which nothing else reaps.
            match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
                0 => {}
                -1 => return Err(io::Error::last_os_error()),
                _ => break,
            }
            if Instant::now() > deadline {
                // SAFETY: as above; the child has not been reaped, so the pid is still its.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, &mut status, 0);
                }
                return Err(io::ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if libc::WIFEXITED(status) {
            Ok(libc::WEXITSTATUS(status))
        } else {
            Err(io::Error::other("ended by a signal"))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn macos_has_the_disclaim_call() {
            assert!(set_disclaim().is_some());
        }

        #[test]
        fn a_disclaimed_program_inherits_no_descriptor_and_no_ignored_signal() {
            use std::os::fd::AsRawFd;
            let short = Duration::from_secs(5);
            let sh = |script: &str| run(Path::new("/bin/sh"), &["-c", script], short);
            let file = std::fs::File::open("/dev/null").unwrap();
            // SAFETY: duplicates an open descriptor to a free number from 100 up, without
            // close-on-exec; it is closed below.
            let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 100) };
            assert!(fd >= 100);
            let seen = sh(&format!("test -e /dev/fd/{fd}"));
            // SAFETY: the descriptor made above.
            unsafe { libc::close(fd) };
            assert_eq!(seen.unwrap(), 1, "descriptor {fd} reached the child");
            assert_eq!(sh("test -e /dev/fd/2").unwrap(), 0);
            // This test binary ignores SIGPIPE, as every Rust program does.
            let e = sh("kill -PIPE $$; exit 0").unwrap_err();
            assert!(e.to_string().contains("signal"), "{e}");
        }

        #[test]
        fn a_disclaimed_program_reports_its_exit_status_and_is_killed_late() {
            let short = Duration::from_secs(5);
            assert_eq!(run(Path::new("/bin/sh"), &["-c", "exit 7"], short).unwrap(), 7);
            let e = run(Path::new("/bin/sleep"), &["5"], Duration::from_millis(200)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
            assert!(run(Path::new("/nonexistent/adb"), &[], short).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_port_follows_the_environment() {
        assert_eq!(server_port(None), 5037);
        assert_eq!(server_port(Some("5041")), 5041);
        assert_eq!(server_port(Some(" 5041 ")), 5041);
        for wrong in ["", "0", "no", "70000"] {
            assert_eq!(server_port(Some(wrong)), 5037, "{wrong}");
        }
    }

    #[tokio::test]
    async fn a_server_that_stops_is_started_again_by_the_next_command() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let started = std::cell::Cell::new(0);
        let count = || async { started.set(started.get() + 1) };
        start_unless_listening(port, count).await;
        assert_eq!(started.get(), 0);
        // Stopped right after it was seen.
        drop(server);
        start_unless_listening(port, count).await;
        assert_eq!(started.get(), 1);
    }

    /// Starts a second adb server on a free port, leaving the shared one alone, and stops
    /// only that one. Run by hand: it changes this process's environment.
    /// `cargo test -p hubbridge-host -- --ignored ensure_server_starts --test-threads=1`
    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "starts a real adb server on a scratch port"]
    async fn ensure_server_starts_a_server_on_a_scratch_port() {
        let adb = crate::adb::find_adb().expect("adb");
        let port = {
            let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            free.local_addr().unwrap().port()
        };
        assert_ne!(port, DEFAULT_SERVER_PORT);
        assert!(!listens(port).await);
        // SAFETY: the test runs alone (see above).
        unsafe {
            std::env::set_var("ANDROID_ADB_SERVER_PORT", port.to_string());
            // The scratch server must not attach to phones on the network.
            std::env::set_var("ADB_MDNS_AUTO_CONNECT", "0");
        }
        ensure_server(&adb).await;
        let up = listens(port).await;
        // `-P` names the scratch server; never a kill without it.
        let stopped = std::process::Command::new(&adb)
            .args(["-P", &port.to_string(), "kill-server"])
            .status()
            .unwrap();
        assert!(up, "nothing listens on {port}");
        assert!(stopped.success());
    }
}
