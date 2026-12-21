//! Handing files to a root process on Linux without trusting what the user can
//! write.
//!
//! `pkexec` runs the helper as root, and the helper, the core, the engines and
//! their configs all live where the user (or anything running as the user) can
//! replace them between the app's last look and root's first use. So nothing
//! is run from there. The app stages the files in its private directory and
//! records their SHA-256 digests from the bytes it staged; `pkexec` runs a
//! fixed `sh` script that, as root, copies the files into a directory only
//! root can write to, checks the digests of those root-owned copies, and only
//! then runs the helper from there and removes the copies when it is done. A file swapped at any moment fails the
//! check or is never looked at again.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Runs as root; see the module's description. Arguments: the root-owned
/// directory, the staging directory, the manifest (`digest name mode` lines),
/// the helper's name in it, then the helper's own arguments.
pub const SCRIPT: &str = r#"set -eu
D=$1; S=$2; M=$3; H=$4; shift 4
umask 077
rm -rf -- "$D"
# The parents are made by root here, so only root can write along the path.
mkdir -p -m 755 -- "${D%/*}"
mkdir -m 755 -- "$D" "$D/assets"
printf '%s\n' "$M" | while read -r sum rel mode; do
  if [ ! -f "$S/$rel" ] || [ -L "$S/$rel" ]; then echo "uniray: $rel is not a regular file" >&2; exit 1; fi
  cp -- "$S/$rel" "$D/$rel"
  chmod "$mode" "$D/$rel"
done
if ! printf '%s\n' "$M" | while read -r sum rel mode; do printf '%s  %s\n' "$sum" "$rel"; done | (cd "$D" && sha256sum -c --quiet - >&2); then
  echo "uniray: the staged files changed, refusing to run them" >&2
  rm -rf -- "$D"
  exit 1
fi
# Not exec'd: the copies (the configs hold the server's credentials) are
# removed once the helper is done. Its stdin, the app's stop signal, stays.
# (A background job's stdin is /dev/null in `sh` unless it is redirected from
# another descriptor than 0.)
exec 3<&0
"$D/$H" "$@" <&3 &
p=$!
trap 'kill -TERM "$p" 2>/dev/null' TERM INT HUP
wait "$p" && rc=0 || rc=$?
while kill -0 "$p" 2>/dev/null; do wait "$p" && rc=0 || rc=$?; done
rm -rf -- "$D"
exit "$rc"
"#;

/// One file for root: where it comes from, its name inside the directory
/// (`assets/x` for assets) and its mode.
pub enum Source<'a> {
    Path(&'a Path),
    Bytes(&'a [u8]),
}

pub struct Item<'a> {
    pub rel: String,
    pub source: Source<'a>,
    pub mode: u32,
}

/// What was staged: the manifest for the script.
pub struct Staged {
    pub manifest: String,
}

/// Where root keeps its copies for the user `uid`. Not under `/run`: it is
/// mounted `noexec` on Debian, Ubuntu and others, and the helper could not be
/// started from there ("Permission denied"). `/var/lib` is on the root file
/// system, which allows execution, and only root writes to it.
pub fn root_dir(uid: u32) -> PathBuf {
    PathBuf::from(format!("/var/lib/uniray/run/uniray-{uid}"))
}

/// Writes the items into `dir` (private to the user, replaced on every run)
/// and returns their manifest, with digests of the bytes written.
pub fn stage(dir: &Path, items: &[Item]) -> std::io::Result<Staged> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(dir.join("assets"))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let mut manifest = String::new();
    for item in items {
        if item.rel.is_empty() || item.rel.contains(|c: char| c.is_whitespace() || c == '\\') || item.rel.contains("..") {
            return Err(std::io::Error::other(format!("cannot hand {:?} to root", item.rel)));
        }
        let to = dir.join(&item.rel);
        // Replaced, not overwritten in place: a running copy cannot be written.
        let _ = std::fs::remove_file(&to);
        let owned;
        let bytes: &[u8] = match &item.source {
            Source::Path(path) => {
                owned = std::fs::read(path)?;
                &owned
            }
            Source::Bytes(bytes) => bytes,
        };
        std::fs::write(&to, bytes)?;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600))?;
        let digest = Sha256::digest(bytes);
        let _ = writeln!(manifest, "{digest:x} {} {:o}", item.rel, item.mode);
    }
    // `printf '%s\n'` in the script adds the final newline itself.
    Ok(Staged { manifest: manifest.trim_end().to_owned() })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("uniray-root-stage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn items(helper: &Path) -> Vec<Item<'_>> {
        vec![
            Item { rel: "uniray-helper".into(), source: Source::Path(helper), mode: 0o755 },
            Item { rel: "config.json".into(), source: Source::Bytes(b"{}"), mode: 0o644 },
            Item { rel: "assets/geoip.dat".into(), source: Source::Bytes(b"ip"), mode: 0o644 },
        ]
    }

    fn run(root: &Path, stage_dir: &Path, manifest: &str) -> std::process::Output {
        use std::io::Write as _;
        use std::process::Stdio;
        let mut child = Command::new("sh")
            .args(["-c", SCRIPT, "sh"])
            .arg(root)
            .arg(stage_dir)
            .arg(manifest)
            .arg("uniray-helper")
            .args(["first", "second"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // What the app writes to its pipe reaches the helper; closing it ends the run.
        child.stdin.take().unwrap().write_all(b"from the app").unwrap();
        child.wait_with_output().unwrap()
    }

    #[test]
    fn root_runs_its_own_verified_copy() {
        let base = temp("ok");
        std::fs::write(base.join("helper"), "#!/bin/sh\necho \"ran $0 $*\"\ncat \"$(dirname \"$0\")/assets/geoip.dat\"\ncat\nexit 3\n").unwrap();
        let stage_dir = base.join("stage");
        let staged = stage(&stage_dir, &items(&base.join("helper"))).unwrap();
        let root = base.join("root");
        let out = run(&root, &stage_dir, &staged.manifest);
        // The helper's own status comes through, and its copies are gone after it.
        assert_eq!(out.status.code(), Some(3), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("ran {}/uniray-helper first second\nipfrom the app", root.display()));
        assert!(!root.exists(), "the copies are removed when the helper is done");
        // The same directory again, as on the next connect, after a swap.
        std::fs::write(stage_dir.join("uniray-helper"), "evil").unwrap();
        let again = run(&root, &stage_dir, &staged.manifest);
        assert!(!again.status.success(), "the swapped helper must be refused");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn the_root_directory_is_made_with_its_parents_outside_run() {
        // `/run` is `noexec` on most distributions: the helper must not be run there.
        assert!(!root_dir(1000).starts_with("/run"));
        let base = temp("parents");
        std::fs::write(base.join("helper"), "#!/bin/sh\necho ok\n").unwrap();
        let stage_dir = base.join("stage");
        let staged = stage(&stage_dir, &items(&base.join("helper"))).unwrap();
        let root = base.join("var/lib/uniray/run/uniray-1000");
        let out = run(&root, &stage_dir, &staged.manifest);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_swapped_file_is_never_run() {
        let base = temp("swap");
        std::fs::write(base.join("helper"), "#!/bin/sh\necho ran\n").unwrap();
        let stage_dir = base.join("stage");
        let staged = stage(&stage_dir, &items(&base.join("helper"))).unwrap();
        // Swapped for another file after the digests were taken.
        std::fs::write(stage_dir.join("uniray-helper"), "#!/bin/sh\necho evil\n").unwrap();
        let out = run(&base.join("root"), &stage_dir, &staged.manifest);
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("evil"));
        assert!(!base.join("root").exists(), "the copies are removed after a failed check");
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn a_symlink_is_not_followed() {
        let base = temp("link");
        std::fs::write(base.join("helper"), "#!/bin/sh\necho ran\n").unwrap();
        let stage_dir = base.join("stage");
        let staged = stage(&stage_dir, &items(&base.join("helper"))).unwrap();
        std::fs::remove_file(stage_dir.join("config.json")).unwrap();
        std::os::unix::fs::symlink("/etc/hostname", stage_dir.join("config.json")).unwrap();
        let out = run(&base.join("root"), &stage_dir, &staged.manifest);
        assert!(!out.status.success());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn names_that_break_the_manifest_are_refused() {
        let base = temp("names");
        let bad = [Item { rel: "a b".into(), source: Source::Bytes(b""), mode: 0o644 }];
        assert!(stage(&base, &bad).is_err());
        std::fs::remove_dir_all(&base).unwrap();
    }
}
