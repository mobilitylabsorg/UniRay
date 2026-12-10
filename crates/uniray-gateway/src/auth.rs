//! The web page's password.
//!
//! `WEB_PASSWORD` (environment or UCI) wins when set. Otherwise the page may
//! offer to generate one: it is shown once, and only its salted hash is kept,
//! in `DATA_DIR/web-auth.json` (mode 0600). With neither the page is open to
//! the whole network, and the page says so until the user sets a password or
//! dismisses the banner.

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 32 symbols without look-alikes, so 24 of them are 120 bits.
const ALPHABET: &[u8; 32] = b"abcdefghjkmnpqrstuvwxyz23456789_";
const PASSWORD_LEN: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// `WEB_PASSWORD` is set; the page cannot change it.
    Env,
    /// A password generated from the page.
    Stored,
    /// No password: anyone who can reach the port is in.
    Open,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Stored {
    /// `salt$hash`, both hex.
    hash: Option<String>,
    /// The "page is open to everyone" banner was dismissed.
    banner_dismissed: bool,
}

pub struct Auth {
    env: Option<String>,
    /// Where the hash lives; `None` when there is no `DATA_DIR`, then the
    /// password lasts until the gateway restarts.
    path: Option<PathBuf>,
    stored: Mutex<Stored>,
}

impl Auth {
    pub fn new(env: Option<String>, data_dir: &std::path::Path) -> Self {
        let path = data_dir.is_dir().then(|| data_dir.join("web-auth.json"));
        let stored = path
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self { env, path, stored: Mutex::new(stored) }
    }

    pub fn mode(&self) -> Mode {
        if self.env.is_some() {
            Mode::Env
        } else if self.stored.lock().unwrap().hash.is_some() {
            Mode::Stored
        } else {
            Mode::Open
        }
    }

    pub fn persistent(&self) -> bool {
        self.path.is_some()
    }

    /// Whether the page should warn that it is open to everyone.
    pub fn banner(&self) -> bool {
        self.mode() == Mode::Open && !self.stored.lock().unwrap().banner_dismissed
    }

    /// Whether `given` opens the page.
    pub fn check(&self, given: &str) -> bool {
        if let Some(password) = &self.env {
            return constant_time_eq(given.as_bytes(), password.as_bytes());
        }
        match &self.stored.lock().unwrap().hash {
            Some(hash) => verify(hash, given),
            None => true,
        }
    }

    pub fn needs_login(&self) -> bool {
        self.mode() != Mode::Open
    }

    /// Makes a new password, keeps its hash and returns the password: the
    /// only time it exists in the clear.
    pub fn generate(&self) -> Result<String, String> {
        if self.env.is_some() {
            return Err("the password is set by WEB_PASSWORD".into());
        }
        let mut random = [0u8; PASSWORD_LEN + 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut random))
            .map_err(|err| format!("no random numbers: {err}"))?;
        let password: String = random[..PASSWORD_LEN].iter().map(|byte| ALPHABET[usize::from(byte & 31)] as char).collect();
        let hash = hash_with(&random[PASSWORD_LEN..], &password);
        let mut stored = self.stored.lock().unwrap();
        stored.hash = Some(hash);
        self.write(&stored)?;
        Ok(password)
    }

    pub fn dismiss_banner(&self) -> Result<(), String> {
        let mut stored = self.stored.lock().unwrap();
        stored.banner_dismissed = true;
        self.write(&stored)
    }

    fn write(&self, stored: &Stored) -> Result<(), String> {
        let Some(path) = &self.path else { return Ok(()) };
        let tmp = path.with_extension("tmp");
        let bytes = serde_json::to_vec(stored).map_err(|err| err.to_string())?;
        let _ = std::fs::remove_file(&tmp);
        use std::io::Write;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut file| file.write_all(&bytes))
            .and_then(|()| std::fs::rename(&tmp, path))
            .map_err(|err| format!("cannot write {}: {err}", path.display()))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn digest(salt: &[u8], password: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(password.as_bytes());
    hex(&hasher.finalize())
}

/// The passwords made here carry 120 bits, so a salted SHA-256 is enough:
/// there is nothing to guess.
fn hash_with(salt: &[u8], password: &str) -> String {
    format!("{}${}", hex(salt), digest(salt, password))
}

fn verify(stored: &str, given: &str) -> bool {
    let Some((salt, expected)) = stored.split_once('$') else { return false };
    let Some(salt) = (0..salt.len() / 2).map(|i| u8::from_str_radix(salt.get(2 * i..2 * i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>() else {
        return false;
    };
    constant_time_eq(digest(&salt, given).as_bytes(), expected.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("uniray-auth-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn open_until_a_password_is_generated_and_it_survives_a_restart() {
        let dir = temp_dir("gen");
        let auth = Auth::new(None, &dir);
        assert_eq!(auth.mode(), Mode::Open);
        assert!(auth.banner() && auth.check("anything"));
        let password = auth.generate().unwrap();
        assert_eq!(password.len(), PASSWORD_LEN);
        assert_eq!(auth.mode(), Mode::Stored);
        assert!(!auth.banner() && auth.check(&password) && !auth.check("wrong") && !auth.check(""));
        let file = std::fs::read_to_string(dir.join("web-auth.json")).unwrap();
        assert!(!file.contains(&password));
        let again = Auth::new(None, &dir);
        assert!(again.check(&password) && !again.check("wrong"));
        let mode = std::os::unix::fs::MetadataExt::mode(&std::fs::metadata(dir.join("web-auth.json")).unwrap());
        assert_eq!(mode & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_environment_password_wins_and_cannot_be_replaced() {
        let dir = temp_dir("env");
        let auth = Auth::new(Some("secret".into()), &dir);
        assert_eq!(auth.mode(), Mode::Env);
        assert!(auth.check("secret") && !auth.check("other") && !auth.banner());
        assert!(auth.generate().is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dismissing_the_banner_is_remembered() {
        let dir = temp_dir("dismiss");
        let auth = Auth::new(None, &dir);
        auth.dismiss_banner().unwrap();
        assert!(!auth.banner() && auth.mode() == Mode::Open);
        assert!(!Auth::new(None, &dir).banner());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn without_a_data_dir_the_password_lasts_in_memory() {
        let auth = Auth::new(None, std::path::Path::new("/nonexistent/uniray"));
        assert!(!auth.persistent());
        let password = auth.generate().unwrap();
        assert!(auth.check(&password) && !auth.check("x"));
    }
}
