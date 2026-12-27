//! The user's own mascot: up to three pictures (one for each state of the
//! connection) in the app's data folder, apart from the state file, which is
//! sent to the frontend at every change.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::prelude::{Engine, BASE64_STANDARD};
use tauri::{AppHandle, Emitter, Manager};

use crate::error::{CmdError, CmdResult};

const CHANGED_EVENT: &str = "custom-mascot";
const STATES: [&str; 3] = ["offline", "connecting", "connected"];
/// The frontend shrinks a picture first; a GIF comes as it is.
const MAX_BYTES: usize = 3 * 1024 * 1024;

fn folder(app: &AppHandle) -> CmdResult<PathBuf> {
    Ok(app.path().app_data_dir().map_err(|err| CmdError::new("io", err.to_string()))?.join("mascot"))
}

/// The type by the content, whatever the sender calls it; only pictures the
/// frontend makes, and no SVG.
fn mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn decode(data_url: &str) -> CmdResult<Vec<u8>> {
    let refused = || CmdError::new("mascotImage", "");
    let (_, content) = data_url.split_once(";base64,").ok_or_else(refused)?;
    if content.len() > MAX_BYTES.div_ceil(3) * 4 {
        return Err(refused());
    }
    let bytes = BASE64_STANDARD.decode(content).map_err(|_| refused())?;
    if bytes.len() > MAX_BYTES || mime(&bytes).is_none() {
        return Err(refused());
    }
    Ok(bytes)
}

fn read(folder: &Path) -> BTreeMap<&'static str, String> {
    STATES
        .into_iter()
        .filter_map(|state| {
            let bytes = std::fs::read(folder.join(state)).ok()?;
            Some((state, format!("data:{};base64,{}", mime(&bytes)?, BASE64_STANDARD.encode(&bytes))))
        })
        .collect()
}

/// Keeps the picture of a state, or removes it (`None`).
fn write(folder: &Path, state: &str, image: Option<&str>) -> CmdResult<()> {
    // The name goes into a path: only the known ones.
    if !STATES.contains(&state) {
        return Err(CmdError::new("mascotImage", ""));
    }
    let path = folder.join(state);
    match image {
        Some(image) => {
            let bytes = decode(image)?;
            std::fs::create_dir_all(folder).map_err(CmdError::io)?;
            let next = folder.join(format!("{state}.new"));
            std::fs::write(&next, bytes).map_err(CmdError::io)?;
            std::fs::rename(&next, &path).map_err(CmdError::io)
        }
        None => match std::fs::remove_file(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(CmdError::io(err)),
            _ => Ok(()),
        },
    }
}

/// State -> data URL, for the pictures there are.
#[tauri::command]
pub async fn custom_mascot(app: AppHandle) -> CmdResult<BTreeMap<&'static str, String>> {
    Ok(read(&folder(&app)?))
}

#[tauri::command]
pub async fn set_custom_mascot(app: AppHandle, state: String, image: Option<String>) -> CmdResult<()> {
    write(&folder(&app)?, &state, image.as_deref())?;
    let _ = app.emit(CHANGED_EVENT, ());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(bytes: &[u8]) -> String {
        format!("data:image/png;base64,{}", BASE64_STANDARD.encode(bytes))
    }

    #[test]
    fn keeps_replaces_and_removes_a_picture() {
        let dir = std::env::temp_dir().join(format!("uniray-mascot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(read(&dir).is_empty());
        let png = url(b"\x89PNG\r\n\x1a\nrest");
        write(&dir, "offline", Some(&png)).unwrap();
        assert_eq!(read(&dir), BTreeMap::from([("offline", png)]));
        // The type comes from the content.
        write(&dir, "offline", Some(&url(b"GIF89a...."))).unwrap();
        assert!(read(&dir)["offline"].starts_with("data:image/gif;"));
        write(&dir, "offline", None).unwrap();
        write(&dir, "offline", None).unwrap();
        assert!(read(&dir).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_what_is_not_a_picture() {
        let dir = std::env::temp_dir().join("uniray-mascot-refused");
        assert!(write(&dir, "../state.json", Some(&url(b"GIF89a"))).is_err());
        assert!(write(&dir, "offline", Some(&url(b"<svg onload=x>"))).is_err());
        assert!(write(&dir, "offline", Some("not a data url")).is_err());
        let mut big = b"GIF89a".to_vec();
        big.resize(MAX_BYTES + 1, 0);
        assert!(write(&dir, "offline", Some(&url(&big))).is_err());
        assert!(!dir.exists());
    }
}
