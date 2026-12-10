//! Domain names for the access log of a TUN.
//!
//! Xray's access log line is written from the inbound's copy of the
//! destination, taken before sniffing: through a TUN it names the IP
//! (`tcp:77.88.44.55:443`) even though the routing went by the domain sniffed
//! from the TLS hello. The domain itself only reaches the info-level log, in
//! two lines that carry the connection's session id:
//!
//! ```text
//! [Info] [1234] proxy/tun: processing from tcp:10.0.0.2:51514 to tcp:77.88.44.55:443
//! [Info] [1234] app/dispatcher: sniffed domain: yandex.ru
//! ```
//!
//! and the access line follows them, so [`Sniffed`] remembers the domain by
//! source and target and puts it into the access line in place of the IP.
//! Nothing here changes how Xray routes: it only reads what Xray prints.

use std::collections::{HashMap, VecDeque};

/// How many connections wait between their `sniffed` line and their access
/// line; each is gone in microseconds, so this only bounds a flood.
const PENDING: usize = 4096;

#[derive(Default)]
pub struct Sniffed {
    /// Session id -> (source, target) of the TUN's `processing` line.
    sessions: HashMap<String, (String, String)>,
    order: VecDeque<String>,
    /// `source target` -> the domain sniffed for that connection.
    names: HashMap<String, String>,
    names_order: VecDeque<String>,
    /// `source target` of access lines that went by with an IP: the core's
    /// access and general logs are written by separate threads, so the
    /// sniffed line may come after the access line.
    accessed: HashMap<String, ()>,
    accessed_order: VecDeque<String>,
}

/// What a line of the core's output is for [`Sniffed::feed`].
#[derive(Debug, PartialEq)]
pub enum Line<'a> {
    /// An info or debug line the tracker used or ignored; it is not for the log
    /// unless the user asked for that level.
    Detail,
    /// An access line, with the target's IP replaced by the sniffed domain if known.
    Access(String),
    /// The domain of an access line that came first: `(source, target, domain)`;
    /// see [`rename`].
    Late(String, String, String),
    /// Anything else: a warning, an error, plain text.
    Other(&'a str),
}

impl Sniffed {
    pub fn feed<'a>(&mut self, line: &'a str) -> Line<'a> {
        if let Some(rest) = after(line, "[Info] ").or_else(|| after(line, "[Debug] ")) {
            // Lines of a connection start with its session id, the core's own with the package.
            let Some((id, message)) = rest.strip_prefix('[').and_then(|rest| rest.split_once("] ")) else { return Line::Detail };
            if let Some(tail) = message.split_once("proxy/tun: processing from ").map(|(_, tail)| tail) {
                if let Some((source, target)) = tail.split_once(" to ") {
                    // A new connection from a source port seen before.
                    self.accessed.remove(&format!("{} {}", source.trim(), target.trim()));
                    self.remember_session(id, source.trim(), target.trim());
                }
            } else if let Some(domain) = message.strip_prefix("app/dispatcher: sniffed domain: ") {
                if let Some((source, target)) = self.sessions.remove(id) {
                    let key = format!("{source} {target}");
                    let domain = domain.trim().to_owned();
                    if self.accessed.remove(&key).is_some() {
                        return Line::Late(source, target, domain);
                    }
                    self.remember_name(key, domain);
                }
            }
            return Line::Detail;
        }
        match self.rewrite(line) {
            Some(rewritten) => Line::Access(rewritten),
            None => Line::Other(line),
        }
    }

    /// `from tcp:S accepted tcp:IP:443 [...]` -> the same with the domain, when
    /// Xray sniffed one for this source and target.
    fn rewrite(&mut self, line: &str) -> Option<String> {
        let (head, rest) = line.split_once(" accepted ")?;
        let source = head.rsplit_once("from ")?.1.trim();
        let target = rest.split_once(' ').map_or(rest, |(target, _)| target);
        let key = format!("{source} {target}");
        let Some(domain) = self.names.remove(&key) else {
            if self.accessed_order.len() >= PENDING {
                if let Some(old) = self.accessed_order.pop_front() {
                    self.accessed.remove(&old);
                }
            }
            self.accessed_order.push_back(key.clone());
            self.accessed.insert(key, ());
            return None;
        };
        rename(line, source, target, &domain)
    }

    fn remember_session(&mut self, id: &str, source: &str, target: &str) {
        if self.order.len() >= PENDING {
            if let Some(old) = self.order.pop_front() {
                self.sessions.remove(&old);
            }
        }
        self.order.push_back(id.to_owned());
        self.sessions.insert(id.to_owned(), (source.to_owned(), target.to_owned()));
    }

    fn remember_name(&mut self, key: String, domain: String) {
        if self.names_order.len() >= PENDING {
            if let Some(old) = self.names_order.pop_front() {
                self.names.remove(&old);
            }
        }
        self.names_order.push_back(key.clone());
        self.names.insert(key, domain);
    }
}

/// The access line `line` of `source` to `target` with `domain` in the
/// target's place; `None` if it is not that line.
pub fn rename(line: &str, source: &str, target: &str, domain: &str) -> Option<String> {
    let (head, rest) = line.split_once(" accepted ")?;
    if head.rsplit_once("from ")?.1.trim() != source {
        return None;
    }
    let (found, tail) = rest.split_once(' ').unwrap_or((rest, ""));
    if found != target {
        return None;
    }
    let (network, address) = target.split_once(':')?;
    let (_, port) = address.rsplit_once(':')?;
    Some(format!("{head} accepted {network}:{domain}:{port} {tail}").trim_end().to_owned())
}

fn after<'a>(line: &'a str, marker: &str) -> Option<&'a str> {
    line.split_once(marker).map(|(_, rest)| rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROCESSING: &str = "2026/12/11 10:00:00.000001 [Info] [1234] proxy/tun: processing from tcp:10.0.0.2:51514 to tcp:77.88.44.55:443";
    const SNIFFED: &str = "2026/12/11 10:00:00.000900 [Info] [1234] app/dispatcher: sniffed domain: yandex.ru";
    const ACCESS: &str = "2026/12/11 10:00:00.001000 from tcp:10.0.0.2:51514 accepted tcp:77.88.44.55:443 [tun -> proxy]";

    #[test]
    fn the_sniffed_domain_replaces_the_ip() {
        let mut sniffed = Sniffed::default();
        assert_eq!(sniffed.feed(PROCESSING), Line::Detail);
        assert_eq!(sniffed.feed(SNIFFED), Line::Detail);
        assert_eq!(
            sniffed.feed(ACCESS),
            Line::Access("2026/12/11 10:00:00.001000 from tcp:10.0.0.2:51514 accepted tcp:yandex.ru:443 [tun -> proxy]".into())
        );
        // Used once: a later connection from the same port is not mislabelled.
        assert_eq!(sniffed.feed(ACCESS), Line::Other(ACCESS));
    }

    #[test]
    fn without_a_sniffed_domain_the_line_stays() {
        let mut sniffed = Sniffed::default();
        sniffed.feed(PROCESSING);
        assert_eq!(sniffed.feed(ACCESS), Line::Other(ACCESS));
    }

    #[test]
    fn other_connections_are_not_mixed_up() {
        let mut sniffed = Sniffed::default();
        sniffed.feed(PROCESSING);
        sniffed.feed("[Info] [99] proxy/tun: processing from tcp:10.0.0.3:1 to tcp:1.1.1.1:443");
        sniffed.feed("[Info] [99] app/dispatcher: sniffed domain: one.one");
        sniffed.feed(SNIFFED);
        let other = "from tcp:10.0.0.3:1 accepted tcp:1.1.1.1:443 [tun -> direct]";
        assert_eq!(sniffed.feed(other), Line::Access("from tcp:10.0.0.3:1 accepted tcp:one.one:443 [tun -> direct]".into()));
        assert!(matches!(sniffed.feed(ACCESS), Line::Access(line) if line.contains("tcp:yandex.ru:443")));
    }

    #[test]
    fn the_domain_may_come_after_the_access_line() {
        let mut sniffed = Sniffed::default();
        sniffed.feed(PROCESSING);
        assert_eq!(sniffed.feed(ACCESS), Line::Other(ACCESS));
        let Line::Late(source, target, domain) = sniffed.feed(SNIFFED) else { panic!("late") };
        assert_eq!((source.as_str(), target.as_str(), domain.as_str()), ("tcp:10.0.0.2:51514", "tcp:77.88.44.55:443", "yandex.ru"));
        assert_eq!(
            rename(ACCESS, &source, &target, &domain).unwrap(),
            "2026/12/11 10:00:00.001000 from tcp:10.0.0.2:51514 accepted tcp:yandex.ru:443 [tun -> proxy]"
        );
        assert_eq!(rename(ACCESS, "tcp:10.0.0.9:1", &target, &domain), None);
    }

    #[test]
    fn udp_and_v6() {
        let mut sniffed = Sniffed::default();
        sniffed.feed("[Info] [5] proxy/tun: processing from udp:[fd00::2]:5000 to udp:[2a02::1]:443");
        sniffed.feed("[Info] [5] app/dispatcher: sniffed domain: ya.ru");
        let line = "from udp:[fd00::2]:5000 accepted udp:[2a02::1]:443 [tun >> proxy-2]";
        assert_eq!(sniffed.feed(line), Line::Access("from udp:[fd00::2]:5000 accepted udp:ya.ru:443 [tun >> proxy-2]".into()));
    }

    #[test]
    fn warnings_and_the_rest_pass_through() {
        let mut sniffed = Sniffed::default();
        assert_eq!(sniffed.feed("[Warning] core: x"), Line::Other("[Warning] core: x"));
        assert_eq!(sniffed.feed("[Info] [7] something else"), Line::Detail);
        assert_eq!(sniffed.feed("2026/12/11 10:00:00 [Info] app/dns: DOH//1.1.1.1 querying: a.b."), Line::Detail);
    }

    #[test]
    fn memory_is_bounded() {
        let mut sniffed = Sniffed::default();
        for id in 0..PENDING * 2 {
            sniffed.feed(&format!("[Info] [{id}] proxy/tun: processing from tcp:10.0.0.2:{id} to tcp:1.1.1.1:443"));
        }
        assert!(sniffed.sessions.len() <= PENDING);
    }
}
