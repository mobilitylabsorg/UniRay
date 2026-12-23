//! Stopping Xray on Windows so that it takes its TUN down itself.
//!
//! Xray cleans up on Ctrl+Break. CREATE_NO_WINDOW gives it a console, only
//! without a window; the helper, a program of the GUI subsystem, has none and
//! may attach to Xray's for the moment of sending. Xray is started as a
//! process group of its own and the event goes to that group, so not to the
//! helper. The engines have consoles of their own and the app none.

use std::io::{self, Write};
use std::process::Child;
use std::time::{Duration, Instant};

/// How long Xray gets to remove its adapter and routes. With the engines' 5 s
/// it stays below the app's HELPER_STOP_TIMEOUT.
#[cfg(windows)]
const GRACE: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);

/// Asks Xray to stop, and kills it if it does not in time. One that is still
/// starting does not listen yet: the event ends it on the spot.
#[cfg(windows)]
pub fn stop(child: &mut Child, log: impl Write) {
    let asked = ctrl_break(child.id());
    wait_or_kill(child, asked, GRACE, log);
}

fn wait_or_kill(child: &mut Child, asked: io::Result<()>, grace: Duration, mut log: impl Write) {
    let deadline = Instant::now() + if asked.is_ok() { grace } else { Duration::ZERO };
    loop {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(POLL);
    }
    let _ = match asked {
        Ok(()) => writeln!(log, "uniray-helper: Xray did not stop in time, killing it"),
        Err(err) => writeln!(
            log,
            "uniray-helper: cannot ask Xray to stop, killing it: {err}"
        ),
    };
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
fn ctrl_break(pid: u32) -> io::Result<()> {
    use windows_sys::core::BOOL;
    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, SetConsoleCtrlHandler,
        CTRL_BREAK_EVENT,
    };

    unsafe extern "system" fn ignore(_event: u32) -> BOOL {
        1
    }
    let checked = |result: BOOL| {
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    // SAFETY: plain Win32 calls; the handler is a static function. It is a
    // second guard should the event reach us after all, and stays installed.
    unsafe {
        checked(AttachConsole(pid))?;
        let sent = checked(SetConsoleCtrlHandler(Some(ignore), 1))
            .and_then(|()| checked(GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid)));
        FreeConsole();
        sent
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(seconds: &str, asked: io::Result<()>, grace: Duration) -> (bool, String) {
        let mut child = Command::new("sleep").arg(seconds).spawn().unwrap();
        let mut log = Vec::new();
        wait_or_kill(&mut child, asked, grace, &mut log);
        (
            child.wait().unwrap().success(),
            String::from_utf8(log).unwrap(),
        )
    }

    #[test]
    fn a_core_that_stops_in_time_is_not_killed() {
        assert_eq!(
            run("0.1", Ok(()), Duration::from_secs(10)),
            (true, String::new())
        );
    }

    #[test]
    fn a_core_that_does_not_stop_or_cannot_be_asked_is_killed() {
        let started = Instant::now();
        let (finished, log) = run("30", Ok(()), Duration::from_millis(100));
        assert!(!finished && log.contains("did not stop in time"));
        let (finished, log) = run(
            "30",
            Err(io::Error::other("no console")),
            Duration::from_secs(30),
        );
        assert!(!finished && log.contains("no console"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
