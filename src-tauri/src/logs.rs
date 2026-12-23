//! Core log lines: a bounded buffer for the log view plus live events.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::app::App;

pub const CAPACITY: usize = 2000;
pub const EVENT: &str = "log";
/// A line already sent got its target's IP replaced by the sniffed domain.
pub const RENAMED_EVENT: &str = "log-renamed";

#[derive(Clone, Debug, Serialize)]
pub struct LogLine {
    pub id: u64,
    /// Unix milliseconds.
    pub time: u64,
    /// `debug`, `info`, `warning`, `error` or `access`.
    pub level: &'static str,
    pub text: String,
    /// The app that made the connection (access lines, desktop): the process
    /// name, when the system told it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Whether the user asked for the core's info lines. Through a TUN the core
/// runs at the info level anyway (see [`sniff_domains`]), and the lines the
/// user did not ask for are read and dropped.
static SHOW_DETAIL: AtomicBool = AtomicBool::new(true);

/// Through a TUN the core's access line names the IP; the domain it sniffed
/// is only in its info lines (see uniray_core::sniffed). Raises the core's
/// log level for that and remembers whether those lines go to the log view.
pub fn sniff_domains(config: &mut serde_json::Value, tun: bool, level: &str) {
    let detail = matches!(level, "info" | "debug");
    SHOW_DETAIL.store(detail || !tun, Ordering::Relaxed);
    let access = config["log"]["access"].as_str().unwrap_or("");
    if tun && !detail && access != "none" && config["log"].is_object() {
        config["log"]["loglevel"] = serde_json::json!("info");
    }
}

/// Feeds a raw core line through `sniffed`: access lines get the sniffed
/// domain, info lines that only carried it are dropped unless asked for.
pub fn feed(app: &AppHandle, sniffed: &mut uniray_core::sniffed::Sniffed, raw: &str) {
    use uniray_core::sniffed::Line;
    match sniffed.feed(raw.trim_end()) {
        Line::Detail => {
            if SHOW_DETAIL.load(Ordering::Relaxed) {
                // Only a sniffed domain: not for the file (see logfile).
                push_line(app, raw, false);
            } else {
                // Hidden from the log view, but the engines' tunnel reports
                // (`[Info] engine: corp[..]: up ..`) still drive the status.
                crate::corp::on_log(app, raw.trim_end());
            }
        }
        Line::Access(renamed) => push(app, &renamed),
        Line::Late(source, target, domain) => rename(app, &source, &target, &domain),
        Line::Other(_) => push(app, raw),
    }
}

/// Puts `domain` into a recent access line of `source` to `target`.
fn rename(app: &AppHandle, source: &str, target: &str, domain: &str) {
    let renamed = {
        let state = app.state::<App>();
        let mut logs = state.logs.lock().unwrap();
        logs.iter_mut().rev().take(256).find_map(|line| {
            let text = uniray_core::sniffed::rename(&line.text, source, target, domain)?;
            line.text = text;
            Some(line.clone())
        })
    };
    if let Some(line) = renamed {
        let _ = app.emit(RENAMED_EVENT, line);
    }
}

/// Records a raw line printed by the core and forwards it to the UI.
pub fn push(app: &AppHandle, raw: &str) {
    push_line(app, raw, true);
}

/// [`push`], and to the log file (desktop) when `to_file`.
fn push_line(app: &AppHandle, raw: &str, to_file: bool) {
    let raw = raw.trim_end();
    // Our own counter reads, once a second: noise in the log.
    if raw.is_empty() || raw.contains(uniray_core::config::TAG_METRICS_IN) {
        return;
    }
    let (level, text) = parse(raw);
    let line = LogLine {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        time: now_millis(),
        level,
        text: text.to_owned(),
        app: if level == "access" { owner_of(text) } else { None },
    };
    {
        let state = app.state::<App>();
        let mut logs = state.logs.lock().unwrap();
        if logs.len() == CAPACITY {
            logs.pop_front();
        }
        logs.push_back(line.clone());
    }
    #[cfg(desktop)]
    if to_file {
        crate::logfile::write(line.time, line.level, &line.text);
    }
    #[cfg(not(desktop))]
    let _ = to_file;
    let _ = app.emit(EVENT, line);
    crate::corp::on_log(app, raw);
}

#[cfg(desktop)]
fn owner_of(text: &str) -> Option<String> {
    crate::owner::of_access_line(text)
}

#[cfg(not(desktop))]
fn owner_of(_text: &str) -> Option<String> {
    None
}

/// The outbound an access log line says a connection to one of `targets`
/// went out through: `from 127.0.0.1:5 accepted tcp:host:443 [mixed -> proxy-7]`
/// gives `proxy-7` (a balancer logs the server it picked, not itself).
/// Targets are `host:port` or `ip:port`: through a TUN the log names the IP.
pub fn access_outbound(text: &str, targets: &[String]) -> Option<String> {
    let (_, destination) = text.split_once(" accepted ")?;
    let destination = destination.split_whitespace().next()?;
    let destination = destination.split_once(':').map_or(destination, |(_, rest)| rest);
    if !targets.iter().any(|target| target == destination) {
        return None;
    }
    let route = text.rsplit_once('[')?.1.strip_suffix(']')?;
    let (_, outbound) = route.split_once(" -> ").or_else(|| route.split_once(" >> "))?;
    let outbound = outbound.trim();
    (!outbound.is_empty()).then(|| outbound.to_owned())
}

/// The id the next line will get; lines of a run starting now have ids from
/// it on.
pub fn mark() -> u64 {
    NEXT_ID.load(Ordering::Relaxed)
}

/// The most recent problem the core reported since `mark`, to explain why it
/// stopped.
pub fn last_problem(logs: &VecDeque<LogLine>, mark: u64) -> Option<String> {
    let since = || logs.iter().rev().take_while(|line| line.id >= mark);
    // The engines of work networks say a lot while they go down: the error
    // that explains the end may be far above the last lines.
    let recent = || since().take(30);
    since()
        .take(400)
        .find(|line| line.level == "error")
        .or_else(|| recent().find(|line| line.level == "warning"))
        // A connection the core accepted explains nothing about its end, and
        // neither does the engine turning the app's own readiness probe away
        // or a work network reporting that it went down with the rest.
        .or_else(|| {
            recent().find(|line| {
                line.level != "access" && !line.text.ends_with(": not Xray") && !line.text.starts_with("ovpn: event")
            })
        })
        .map(|line| line.text.clone())
}

/// The last error in a core log file's text, as the journal would show it.
pub fn last_error_line(text: &str) -> Option<String> {
    text.lines().rev().map(|line| parse(line.trim_end())).find(|(level, _)| *level == "error").map(|(_, text)| text.to_owned())
}

/// Splits an Xray log line into level and message, dropping the timestamp:
///
/// ```text
/// 2026/10/07 00:59:53.168212 [Warning] common/errors: ...
/// 2026/10/07 00:59:53.168212 from 127.0.0.1:53170 accepted tcp:example.com:443 [mixed -> proxy]
/// ```
pub fn parse(raw: &str) -> (&'static str, &str) {
    let text = strip_timestamp(raw);
    for (prefix, level) in [
        ("[Debug]", "debug"),
        ("[Info]", "info"),
        ("[Warning]", "warning"),
        ("[Error]", "error"),
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return (level, rest.trim_start());
        }
    }
    if text.starts_with("from ") && text.contains(" accepted ") {
        ("access", text)
    } else if let Some(rest) = text.strip_prefix("uniray-helper:") {
        (helper_level(rest.trim_start()), text)
    } else if text.starts_with("Failed to start") || text.starts_with("Error ") {
        ("error", text)
    } else {
        ("info", text)
    }
}

/// The level of a line the elevated helper writes to stderr: an error unless
/// it is one of the lines that only report progress or a harmless fallback.
fn helper_level(message: &str) -> &'static str {
    const INFO: [&str; 3] = ["TUN DNS ready", "the system's DNS goes into", "the Kill Switch was armed before shutdown; idle block restored"];
    const WARNING: [&str; 6] = [
        "Xray did not stop in time",
        "cannot ask Xray to stop",
        "no systemd-resolved",
        "the system's DNS is left as it is",
        "its DNS is not restored",
        "dropping the saved DNS servers",
    ];
    if INFO.iter().any(|known| message.starts_with(known)) {
        "info"
    } else if WARNING.iter().any(|known| message.contains(known)) {
        "warning"
    } else {
        "error"
    }
}

fn strip_timestamp(raw: &str) -> &str {
    let mut parts = raw.splitn(3, ' ');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(date), Some(time), Some(rest))
            if date.len() == 10
                && date.bytes().all(|b| b.is_ascii_digit() || b == b'/')
                && time.bytes().all(|b| b.is_ascii_digit() || b == b':' || b == b'.') =>
        {
            rest
        }
        _ => raw,
    }
}

/// Follows log files of a core whose output we do not get on a pipe (the
/// in-process core on mobile, the elevated one on Windows and macOS), feeding
/// new lines to [`push`] until the returned task is aborted.
#[cfg(any(mobile, windows, target_os = "macos"))]
pub fn tail(app: AppHandle, paths: Vec<std::path::PathBuf>) -> tauri::async_runtime::JoinHandle<()> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    tauri::async_runtime::spawn(async move {
        let mut offsets = vec![0u64; paths.len()];
        let mut pending = vec![String::new(); paths.len()];
        // One for all the files: on mobile the access lines and the info
        // lines with the domains are in different files.
        let mut sniffed = uniray_core::sniffed::Sniffed::default();
        loop {
            for (index, path) in paths.iter().enumerate() {
                let Ok(mut file) = tokio::fs::File::open(path).await else { continue };
                if file.seek(std::io::SeekFrom::Start(offsets[index])).await.is_err() {
                    continue;
                }
                let mut chunk = Vec::new();
                let Ok(read) = file.read_to_end(&mut chunk).await else { continue };
                offsets[index] += read as u64;
                pending[index].push_str(&String::from_utf8_lossy(&chunk));
                // Keep an unfinished last line for the next round.
                while let Some(end) = pending[index].find('\n') {
                    let line: String = pending[index].drain(..=end).collect();
                    feed(&app, &mut sniffed, &line);
                }
            }
            let visible = app.state::<crate::app::App>().visible.load(std::sync::atomic::Ordering::Relaxed);
            let sleep_interval = if visible {
                if cfg!(mobile) {
                    std::time::Duration::from_millis(1000)
                } else {
                    std::time::Duration::from_millis(400)
                }
            } else {
                std::time::Duration::from_secs(10)
            };
            tokio::time::sleep(sleep_interval).await;
        }
    })
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

pub fn now_secs() -> i64 {
    (now_millis() / 1000) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xray_lines() {
        assert_eq!(
            parse("2026/10/07 00:59:53.168212 [Warning] common/errors: deprecated"),
            ("warning", "common/errors: deprecated")
        );
        assert_eq!(
            parse("2026/10/07 00:59:53.168212 from 127.0.0.1:53170 accepted tcp:example.com:443 [mixed -> proxy]"),
            ("access", "from 127.0.0.1:53170 accepted tcp:example.com:443 [mixed -> proxy]")
        );
        assert_eq!(parse("Xray 26.9.30 (Xray, Penetrates Everything.)"), ("info", "Xray 26.9.30 (Xray, Penetrates Everything.)"));
        assert_eq!(parse("Failed to start: main: bad config").0, "error");
        assert_eq!(parse("uniray-helper: cannot start xray").0, "error");
    }

    #[test]
    fn access_lines_name_the_outbound() {
        let targets = ["www.cloudflare.com:443".to_owned(), "104.16.124.96:443".to_owned()];
        let outbound = |line: &str| access_outbound(line, &targets);
        assert_eq!(
            outbound("from tcp:127.0.0.1:49290 accepted tcp:www.cloudflare.com:443 [mixed -> proxy-fi]").as_deref(),
            Some("proxy-fi")
        );
        // Through a TUN the destination is the address the app connected to.
        assert_eq!(
            outbound("from tcp:172.19.0.1:41234 accepted tcp:104.16.124.96:443 [tun >> proxy-7]").as_deref(),
            Some("proxy-7")
        );
        assert_eq!(outbound("from 1.2.3.4:5 accepted tcp:104.16.124.97:443 [tun -> proxy]"), None);
        assert_eq!(outbound("from 1.2.3.4:5 accepted tcp:example.com:443 [mixed -> proxy]"), None);
        assert_eq!(outbound("[Warning] www.cloudflare.com:443 [x -> y]"), None);
    }

    #[test]
    fn helper_progress_is_not_an_error() {
        assert_eq!(parse("uniray-helper: TUN DNS ready").0, "info");
        assert_eq!(parse("uniray-helper: the system's DNS goes into utun9 (Wi-Fi)").0, "info");
        assert_eq!(parse("uniray-helper: utun9 did not appear; the system's DNS is left as it is").0, "warning");
        assert_eq!(parse("uniray-helper: TUN DNS startup failed: no DNS answer through utun9").0, "error");
        assert_eq!(parse("uniray-helper: cannot arm Kill Switch: x").0, "error");
        // Not why a run ended, only how.
        assert_eq!(parse("uniray-helper: Xray did not stop in time, killing it").0, "warning");
        assert_eq!(parse("uniray-helper: cannot ask Xray to stop, killing it: x").0, "warning");
    }

    #[test]
    fn last_problem_prefers_errors() {
        let line = |id, level, text: &str| LogLine { id, time: 0, level, text: text.into(), app: None };
        let logs: VecDeque<LogLine> = [
            line(1, "error", "the real cause"),
            line(2, "warning", "a later warning"),
            line(3, "info", "bye"),
        ]
        .into();
        assert_eq!(last_problem(&logs, 1).as_deref(), Some("the real cause"));
        // Lines of earlier runs do not explain this one.
        assert_eq!(last_problem(&logs, 2).as_deref(), Some("a later warning"));
        assert_eq!(last_problem(&logs, 3).as_deref(), Some("bye"));
        assert_eq!(last_problem(&logs, 4), None);
        // Access lines are traffic, not a reason.
        let logs: VecDeque<LogLine> = [
            line(1, "info", "started"),
            line(2, "access", "from 10.0.0.45:41314 accepted tcp:149.154.167.92:5222 [tun -> proxy]"),
        ]
        .into();
        assert_eq!(last_problem(&logs, 1).as_deref(), Some("started"));
        assert_eq!(last_problem(&logs, 2), None);
        assert_eq!(last_problem(&VecDeque::new(), 0), None);
        // The readiness probe the engine turns away is not why the core stopped.
        let logs: VecDeque<LogLine> =
            [line(1, "info", "engine: refused a connection from 127.0.0.1:5: not Xray")].into();
        assert_eq!(last_problem(&logs, 1), None);
        // Work networks going down do not bury the error above them.
        let mut logs: VecDeque<LogLine> = [line(1, "error", "Failed to start: Unknown security")].into();
        logs.extend((2..80).map(|id| line(id, "info", "ovpn: event DISCONNECTED")));
        assert_eq!(last_problem(&logs, 1).as_deref(), Some("Failed to start: Unknown security"));
        assert_eq!(last_problem(&logs, 2), None);
    }

    #[test]
    fn the_core_logs_last_error_is_found_in_the_file() {
        let text = "uniray-helper: TUN DNS ready\n2026/12/10 04:00:01 [Info] engine: refused a connection from 127.0.0.1:5: not Xray\n\
            Failed to start: infra/conf/serial: failed to add system route 224.0.0.0/4: file exists\n";
        assert_eq!(
            last_error_line(text).as_deref(),
            Some("Failed to start: infra/conf/serial: failed to add system route 224.0.0.0/4: file exists")
        );
        assert_eq!(last_error_line("all well\n"), None);
    }

    #[test]
    fn a_tun_core_logs_at_info_for_the_sniffed_domains() {
        let level = |tun: bool, user: &str, access: &str| {
            let mut config = serde_json::json!({ "log": { "loglevel": user, "access": access } });
            sniff_domains(&mut config, tun, user);
            config["log"]["loglevel"].as_str().unwrap().to_owned()
        };
        assert_eq!(level(true, "warning", ""), "info");
        assert_eq!(level(true, "debug", ""), "debug");
        assert_eq!(level(false, "warning", ""), "warning");
        // No access log, no domains to put into it.
        assert_eq!(level(true, "warning", "none"), "warning");
    }
}
