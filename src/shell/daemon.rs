/*
Running in the background, and the log, after astralia-shell: one line per message to stderr and to
`$XDG_STATE_HOME/mate/mate.log` (else `~/.local/state`), moved to `mate.log.1` at startup once past `MAX_LOG_BYTES`.
*/

use std::{
    backtrace::Backtrace,
    ffi::CStr,
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::net::UnixDatagram,
    path::PathBuf,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use log::{Level, LevelFilter, Log, Metadata, Record};

const MAX_LOG_BYTES: u64 = 1024 * 1024;

struct Logger {
    file: Mutex<Option<File>>,
    level: Level,
}

fn format_line(stamp: &str, millis: u32, level: &str, message: &str) -> String {
    format!("[{stamp}.{millis:03}] [{level}] {message}\n")
}

/// Local time to the second, and the milliseconds.
fn now() -> (String, u32) {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = elapsed.as_secs() as libc::time_t;
    // SAFETY: `tm` is plain data; `localtime_r` only writes into it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&secs, &mut tm) };
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    );
    (stamp, elapsed.subsec_millis())
}

/// Everything of ours up to `level`; dependencies only from `warn` up.
fn wanted(target: &str, level: Level, max: Level) -> bool {
    if target.starts_with(env!("CARGO_CRATE_NAME")) { level <= max } else { level <= Level::Warn }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        wanted(metadata.target(), metadata.level(), self.level)
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let (stamp, millis) = now();
        let level = record.level().as_str().to_ascii_lowercase();
        let line = format_line(&stamp, millis, &level, &record.args().to_string());
        let _ = std::io::stderr().write_all(line.as_bytes());
        if let Ok(mut file) = self.file.lock()
            && let Some(file) = file.as_mut()
        {
            let _ = file.write_all(line.as_bytes());
            let _ = file.flush();
        }
    }

    fn flush(&self) {}
}

fn state_path_in(state_home: &str, home: &str, name: &str) -> PathBuf {
    let base = if state_home.is_empty() { PathBuf::from(home).join(".local/state") } else { PathBuf::from(state_home) };
    base.join("mate").join(name)
}

/// `name` in mate's state directory, which this creates.
pub fn state_path(name: &str) -> PathBuf {
    let var = |k| std::env::var(k).unwrap_or_default();
    let path = state_path_in(&var("XDG_STATE_HOME"), &var("HOME"), name);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    path
}

fn open_file() -> Option<File> {
    let path = state_path("mate.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let mut rotated = path.clone().into_os_string();
        rotated.push(".1");
        let _ = fs::rename(&path, rotated);
    }
    OpenOptions::new().create(true).append(true).open(&path).ok()
}

/// Installs the stderr and file logger, ours up to `debug` when `debug` else `info`, and a panic hook that logs a backtrace.
pub fn init_log(debug: bool) {
    let level = if debug { Level::Debug } else { Level::Info };
    let logger = Box::leak(Box::new(Logger { file: Mutex::new(open_file()), level }));
    if log::set_logger(logger).is_ok() {
        log::set_max_level(LevelFilter::Debug);
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("{info}\n{}", Backtrace::force_capture());
        default_hook(info);
    }));
}

/// Holds `mate.lock` for the life of the process, the fork included; false if another mate already holds it.
pub fn lock_instance() -> bool {
    let Ok(file) = OpenOptions::new().create(true).truncate(false).write(true).open(state_path("mate.lock")) else {
        // No state directory: run unguarded rather than not at all.
        log::warn!("cannot open lock file, skipping the single-instance check");
        return true;
    };
    match file.try_lock() {
        Ok(()) => {
            // The lock lives as long as this descriptor.
            std::mem::forget(file);
            true
        }
        Err(fs::TryLockError::WouldBlock) => false,
        Err(fs::TryLockError::Error(e)) => {
            log::warn!("lock: {e}, skipping the single-instance check");
            true
        }
    }
}

/// `mate.sock`, where `mate scale` and `mate visibility` reach the running mate; call while holding the lock.
pub fn command_socket() -> Option<UnixDatagram> {
    let path = state_path("mate.sock");
    // Left by a mate that died; the lock says none runs.
    let _ = fs::remove_file(&path);
    UnixDatagram::bind(&path)
        .and_then(|s| s.set_nonblocking(true).map(|_| s))
        .inspect_err(|e| {
            log::warn!("cannot bind {}: {e}, `mate scale` and `mate visibility` won't reach this mate", path.display())
        })
        .ok()
}

fn redirect(target: libc::c_int, path: &CStr, flags: libc::c_int) {
    // SAFETY: plain fd syscalls on owned descriptors.
    unsafe {
        let fd = libc::open(path.as_ptr(), flags | libc::O_CLOEXEC);
        if fd >= 0 {
            libc::dup2(fd, target);
            libc::close(fd);
        }
    }
}

/// Detaches from the terminal: forks, leaves the parent, starts a session and points stdio at `/dev/null`.
pub fn daemonize() {
    // SAFETY: called before any thread starts, so fork is sound.
    match unsafe { libc::fork() } {
        pid if pid < 0 => {
            log::error!("fork: {}", std::io::Error::last_os_error());
            std::process::exit(1);
        }
        0 => {}
        _ => unsafe { libc::_exit(0) },
    }
    unsafe { libc::setsid() };
    if let Err(e) = std::env::set_current_dir("/") {
        log::error!("chdir /: {e}");
    }
    redirect(libc::STDIN_FILENO, c"/dev/null", libc::O_RDONLY);
    redirect(libc::STDOUT_FILENO, c"/dev/null", libc::O_WRONLY);
    redirect(libc::STDERR_FILENO, c"/dev/null", libc::O_WRONLY);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_chatter_is_filtered() {
        assert!(wanted("mate::motion", Level::Info, Level::Info));
        assert!(!wanted("mate::motion", Level::Debug, Level::Info));
        assert!(wanted("mate::motion", Level::Debug, Level::Debug));
        assert!(!wanted("wgpu_core::device", Level::Info, Level::Debug));
        assert!(wanted("wgpu_core::device", Level::Warn, Level::Info));
    }

    #[test]
    fn line_and_path() {
        assert_eq!(format_line("2026-12-12 23:44:01", 7, "info", "hi"), "[2026-12-12 23:44:01.007] [info] hi\n");
        assert_eq!(state_path_in("/state", "/home/k", "mate.log"), PathBuf::from("/state/mate/mate.log"));
        assert_eq!(state_path_in("", "/home/k", "mate.log"), PathBuf::from("/home/k/.local/state/mate/mate.log"));
    }
}
