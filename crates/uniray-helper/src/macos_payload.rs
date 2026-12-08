//! The privileged part of the app: what the installed copy runs as root.
//!
//! The application and the daemon digest it under the same bundle layout, to
//! tell whether a rebuild touched the helper, an engine or the geo bases. Only
//! then is the root-owned copy reinstalled and the password asked again; a
//! change to the GUI or to the core's config does not.

use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

/// Bundle-relative paths the daemon executes as root, in a fixed order.
const PAYLOAD: [&str; 8] = [
    "Contents/MacOS/uniray-helper",
    "Contents/MacOS/uniray-xray",
    "Contents/MacOS/uniray-engine",
    "Contents/MacOS/uniray-ovpn",
    "Contents/MacOS/uniray-naive",
    "Contents/MacOS/uniray-cp",
    "Contents/Resources/resources/geoip.dat",
    "Contents/Resources/resources/geosite.dat",
];

/// SHA-256 over the names and the contents of the privileged part of the
/// bundle whose root directory is `app`.
pub fn digest(app: &Path) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    for relative in PAYLOAD {
        let mut file = std::fs::File::open(app.join(relative))?;
        hasher.update(relative.as_bytes());
        hasher.update([0u8]);
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
    }
    Ok(hasher.finalize().into())
}

/// The digest as the protocol carries it.
pub fn hex(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_file_changes_the_digest() {
        let root = std::env::temp_dir().join(format!("uniray-payload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(root.join("Contents/Resources/resources")).unwrap();
        for relative in PAYLOAD {
            std::fs::write(root.join(relative), relative.as_bytes()).unwrap();
        }
        let intact = digest(&root).unwrap();
        std::fs::write(root.join(PAYLOAD[1]), b"changed").unwrap();
        assert_ne!(digest(&root).unwrap(), intact);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(hex(&intact).len(), 64);
    }
}
