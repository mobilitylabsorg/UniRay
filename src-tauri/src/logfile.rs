//! The log on disk, for a failure to be looked at after the fact: the lines
//! of the log view in `<app data>/logs/uniray.log` (mode 600 on Unix), up to
//! [`LIMIT`] bytes, then moved to `uniray.log.1` (the one before is
//! dropped), so at most two files.
//!
//! What would say where the user went stays out: the core's access lines
//! and its lines about single connections (`[Info] [1234567] proxy/...:
//! tcp:example.com:443`), and the info lines that only carry a sniffed
//! domain (see `logs::feed`). The app never logs passwords, one-time codes
//! or the hardware key's PIN, and neither do the engine and its clients.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The size at which the file moves to `.1`.
pub const LIMIT: u64 = 4 << 20;

struct LogFile {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

static LOG: Mutex<Option<LogFile>> = Mutex::new(None);

/// Starts the log in `dir` (made if needed).
pub fn init(dir: &Path) {
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join("uniray.log");
    let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    *LOG.lock().unwrap() = Some(LogFile { path, file: None, size });
}

/// Whether a line of `level` goes to the file.
pub fn wanted(level: &str, text: &str) -> bool {
    if level == "access" || level == "debug" {
        return false;
    }
    // Xray's lines about one connection start with its id: "[1234567] ...".
    let connection = text
        .strip_prefix('[')
        .and_then(|rest| rest.split_once(']'))
        .is_some_and(|(id, _)| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
    !connection
}

/// Appends a line (time in Unix milliseconds) if [`wanted`].
pub fn write(time: u64, level: &str, text: &str) {
    if !wanted(level, text) {
        return;
    }
    let mut guard = LOG.lock().unwrap();
    let Some(log) = guard.as_mut() else { return };
    let line = format!("{} [{level}] {}\n", timestamp(time), text.replace(['\r', '\n'], " "));
    if log.size + line.len() as u64 > LIMIT {
        log.file = None;
        let _ = std::fs::rename(&log.path, log.path.with_extension("log.1"));
        log.size = 0;
    }
    if log.file.is_none() {
        log.file = open(&log.path);
    }
    if let Some(file) = log.file.as_mut() {
        if file.write_all(line.as_bytes()).is_ok() {
            log.size += line.len() as u64;
        } else {
            log.file = None;
        }
    }
}

fn open(path: &Path) -> Option<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).ok()
}

/// `2026-12-14T17:41:39.123Z`: UTC, whatever the computer's zone.
fn timestamp(millis: u64) -> String {
    let secs = millis / 1000;
    let (days, rest) = (secs / 86_400, secs % 86_400);
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        millis % 1000
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_out_where_the_user_went() {
        assert!(wanted("info", "engine: corp[1]: up {}"));
        assert!(wanted("error", "Failed to start: main: bad config"));
        assert!(wanted("warning", "[Info] corp: zb: reconnecting"));
        assert!(!wanted("access", "from 127.0.0.1:5 accepted tcp:example.com:443 [mixed -> proxy]"));
        assert!(!wanted("info", "[3394201755] proxy/socks: TCP Connect request to tcp:example.com:443"));
        assert!(!wanted("warning", "[42] app/dispatcher: sniffed domain: example.com"));
        assert!(!wanted("debug", "anything"));
    }

    #[test]
    fn utc_timestamps() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(timestamp(1_797_270_099_123), "2026-12-14T17:41:39.123Z");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn two_files_at_most() {
        let dir = std::env::temp_dir().join(format!("uniray-logfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        init(&dir);
        let line = "x".repeat(1000);
        for _ in 0..(LIMIT / 1000 * 2 + 10) {
            write(0, "info", &line);
        }
        let current = std::fs::metadata(dir.join("uniray.log")).unwrap().len();
        let previous = std::fs::metadata(dir.join("uniray.log.1")).unwrap().len();
        assert!(current <= LIMIT && previous <= LIMIT && previous > LIMIT / 2, "{current} {previous}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        *LOG.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
