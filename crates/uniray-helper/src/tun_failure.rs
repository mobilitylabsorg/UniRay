//! Why a TUN start failed its DNS check: the helper writes it as a log line,
//! the app (which includes this file) reads the line back and picks the
//! message for the user.

const PREFIX: &str = "uniray-helper: TUN DNS startup failed:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunFailure {
    /// The core answers through the tunnel, but what has to come from outside
    /// (through the server) does not.
    Server,
    /// The adapter is up, but nothing answers through it.
    Tunnel,
    /// The core never got the adapter up.
    Adapter,
    /// Anything else: the line itself says what.
    Other,
}

impl TunFailure {
    const TAGGED: [(Self, &'static str); 3] = [
        (
            Self::Server,
            "server: the tunnel works, but no DNS answer came through it",
        ),
        (
            Self::Tunnel,
            "tunnel: the adapter is up, but the core does not answer through it",
        ),
        (
            Self::Adapter,
            "adapter: the core did not bring the adapter up",
        ),
    ];

    /// `answered`: the core itself answered through the tunnel. `configured`:
    /// the adapter is there, with the address the core gives it.
    pub fn of(answered: bool, configured: bool) -> Self {
        match (answered, configured) {
            (true, _) => Self::Server,
            (false, true) => Self::Tunnel,
            (false, false) => Self::Adapter,
        }
    }

    /// The log line, `detail` being the technical reason.
    pub fn line(self, detail: &str) -> String {
        match Self::TAGGED.iter().find(|(failure, _)| *failure == self) {
            Some((_, text)) => format!("{PREFIX} {text} ({detail})"),
            None => format!("{PREFIX} {detail}"),
        }
    }

    /// The failure `line` reports, `None` for any other line.
    pub fn parse(line: &str) -> Option<Self> {
        let rest = line.strip_prefix(PREFIX)?.trim_start();
        let tag = |text: &str| text.split_once(':').map(|(tag, _)| tag.to_owned());
        let tagged = Self::TAGGED
            .iter()
            .find(|(_, text)| tag(text) == tag(rest))
            .map(|(failure, _)| *failure);
        // A macOS helper installed before the tags could not tell more.
        let untagged = || {
            if rest.starts_with("no DNS answer through") {
                Self::Server
            } else {
                Self::Other
            }
        };
        Some(tagged.unwrap_or_else(untagged))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_is_blamed_only_when_the_core_answered() {
        assert_eq!(TunFailure::of(true, true), TunFailure::Server);
        assert_eq!(TunFailure::of(false, true), TunFailure::Tunnel);
        assert_eq!(TunFailure::of(false, false), TunFailure::Adapter);
    }

    #[test]
    fn a_written_line_reads_back() {
        for failure in [
            TunFailure::Server,
            TunFailure::Tunnel,
            TunFailure::Adapter,
            TunFailure::Other,
        ] {
            // The system's text is localized and may hold anything.
            let line = failure.line("Получен недопустимый аргумент: server: (os error 10022)");
            assert_eq!(TunFailure::parse(&line), Some(failure), "{line}");
        }
    }

    #[test]
    fn other_lines_and_older_helpers() {
        assert_eq!(TunFailure::parse("uniray-helper: TUN DNS ready"), None);
        assert_eq!(
            TunFailure::parse("[Error] uniray-helper: TUN DNS startup failed: server: x"),
            None
        );
        let old = |text: &str| TunFailure::parse(&format!("{PREFIX} {text}"));
        assert_eq!(old("no DNS answer through utun9"), Some(TunFailure::Server));
        assert_eq!(
            old("cannot find active network service for TUN DNS"),
            Some(TunFailure::Other)
        );
        assert_eq!(old(""), Some(TunFailure::Other));
    }
}
