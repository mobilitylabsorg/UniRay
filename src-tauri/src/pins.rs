//! The hardware keys' PINs (see `uniray_core::corp`, `hardware_key`) of
//! the live connection's networks, in this process's memory only: never in
//! `state.json`, never in the log.
//!
//! The PIN is asked when a network connects and then kept while it stays
//! in the connection, so that the app's own restarts of the run - for the
//! networks a server pushed, another server, changed settings, a reconnect
//! of the network - do not ask again (the engine keeps it too, for its own
//! reconnects within a run; each run gets it in its config file, mode 600,
//! which the engine removes once read). It is forgotten when the network
//! leaves the connection (switched off, the VPN disconnected, a run that
//! ended or failed) and when the engine says "pin forgotten": a wrong or
//! blocked PIN, the key taken out or another one in its place.

use std::future::Future;
use std::sync::Mutex;

use crate::error::CmdResult;

/// PINs by network id.
pub struct PinCache(Mutex<Vec<(String, String)>>);

/// The app's PINs.
pub static PINS: PinCache = PinCache::new();

impl PinCache {
    pub const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// The PIN kept for network `id`.
    pub fn get(&self, id: &str) -> Option<String> {
        self.0.lock().unwrap().iter().find(|(known, _)| known == id).map(|(_, pin)| pin.clone())
    }

    /// Keeps `pin` for network `id`, in place of any other.
    pub fn put(&self, id: &str, pin: &str) {
        self.forget(id);
        self.0.lock().unwrap().push((id.to_owned(), pin.to_owned()));
    }

    /// Forgets network `id`'s PIN.
    pub fn forget(&self, id: &str) {
        self.retain(|known| known != id);
    }

    /// Forgets the PINs of the networks not in `ids`.
    pub fn keep(&self, ids: &[String]) {
        self.retain(|known| ids.iter().any(|id| id == known));
    }

    /// Forgets them all.
    pub fn clear(&self) {
        self.retain(|_| false);
    }

    fn retain(&self, keep: impl Fn(&str) -> bool) {
        let mut pins = self.0.lock().unwrap();
        let mut index = 0;
        while index < pins.len() {
            if keep(&pins[index].0) {
                index += 1;
            } else {
                wipe(pins.swap_remove(index).1);
            }
        }
    }

    /// Network `id`'s PIN: the one kept, else what `ask` gets from the user,
    /// which is then kept.
    pub async fn or_ask<F, Fut>(&self, id: &str, ask: F) -> CmdResult<String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = CmdResult<String>>,
    {
        if let Some(pin) = self.get(id) {
            return Ok(pin);
        }
        let pin = ask().await?;
        self.put(id, &pin);
        Ok(pin)
    }
}

/// Overwrites a PIN's bytes before they are freed.
fn wipe(pin: String) {
    let mut bytes = pin.into_bytes();
    for byte in bytes.iter_mut() {
        // Volatile: not optimised away as a write nobody reads.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn asker<'a>(asked: &'a AtomicUsize, pin: &'a str) -> impl FnOnce() -> std::future::Ready<CmdResult<String>> + 'a {
        move || {
            asked.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Ok(pin.to_owned()))
        }
    }

    fn run<T>(future: impl Future<Output = T>) -> T {
        tauri::async_runtime::block_on(future)
    }

    // The run restarts for what the server pushed (and for anything else the
    // app restarts it for): the PIN typed for the first run is used again.
    #[test]
    fn a_restart_does_not_ask_again() {
        let pins = PinCache::new();
        let asked = AtomicUsize::new(0);
        let live = vec!["a".to_owned(), "b".to_owned()];
        for _run in 0..3 {
            pins.keep(&live);
            assert_eq!(run(pins.or_ask("a", asker(&asked, "123456"))).unwrap(), "123456");
        }
        assert_eq!(asked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn forgotten_when_the_network_leaves_or_the_engine_says_so() {
        let pins = PinCache::new();
        let asked = AtomicUsize::new(0);
        run(pins.or_ask("a", asker(&asked, "111111"))).unwrap();
        run(pins.or_ask("b", asker(&asked, "222222"))).unwrap();
        // "pin forgotten" (a wrong PIN, the key taken out): asked again.
        pins.forget("a");
        assert_eq!(run(pins.or_ask("a", asker(&asked, "333333"))).unwrap(), "333333");
        assert_eq!(asked.load(Ordering::SeqCst), 3);
        // Switched off: the run without it keeps only the others'.
        pins.keep(&["a".to_owned()]);
        assert_eq!(pins.get("a").as_deref(), Some("333333"));
        assert_eq!(pins.get("b"), None);
        // Disconnected.
        pins.clear();
        assert_eq!(pins.get("a"), None);
    }

    #[test]
    fn a_cancelled_question_keeps_nothing() {
        let pins = PinCache::new();
        let cancelled = || std::future::ready(Err(crate::error::CmdError::new("pinCancelled", "not entered")));
        assert!(run(pins.or_ask("a", cancelled)).is_err());
        assert_eq!(pins.get("a"), None);
    }
}
