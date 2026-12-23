//! Update the application and its matched Chromium runtime as a single bundle.

use std::path::Path;

#[cfg(windows)]
const ASSET: &str = "tachyon-windows-x64.zip";
#[cfg(target_os = "linux")]
const ASSET: &str = "tachyon-linux-x64.deb";
#[cfg(target_os = "macos")]
const ASSET: &str = "tachyon-macos-arm64.tar.gz";

/// Where releases are published. Every build of main is one, so "latest" is the newest main.
pub const RELEASES_API: &str = "https://api.github.com/repos/kimberlite22/tachyon/releases/latest";

/// This build's version: the crate's, plus the GitHub run number on GitHub's builds ("0.1.0.57").
pub const VERSION: &str = env!("TACHYON_VERSION");

/// The commit GitHub built this from; `None` for builds made anywhere else.
pub const COMMIT: Option<&str> = option_env!("TACHYON_COMMIT");

/// Pinned Chromium Embedded Framework crate version compiled into this binary.
pub const CEF_VERSION: &str = env!("TACHYON_CEF_VERSION");

/// What one check found: the newest published tag, its commit when known, and its bundle when newer.
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub latest: Option<String>,
    pub latest_commit: Option<String>,
    pub update: Option<Available>,
}

/// A release newer than what is running.
#[derive(Clone, Debug, PartialEq)]
pub struct Available {
    pub version: String,
    pub commit: Option<String>,
    pub url: String,
    pub sha256: String,
}

/// Splits "v1.2.3" into numbers, ignoring anything that is not a number.
fn version_parts(version: &str) -> Vec<u32> {
    version
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .map(|part| {
            part.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .take_while(|digits| !digits.is_empty())
        .filter_map(|digits| digits.parse().ok())
        .collect()
}

/// True when `candidate` is a strictly newer version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (a, b) = (version_parts(candidate), version_parts(current));
    if a.is_empty() {
        return false;
    }
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x > y;
        }
    }
    false
}

fn release_commit(value: &serde_json::Value) -> Option<String> {
    value["target_commitish"]
        .as_str()
        .map(str::trim)
        .filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .map(|s| s.to_ascii_lowercase())
}

fn parse_checked(json: &str, current: &str) -> Checked {
    let value: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let latest = value["tag_name"]
        .as_str()
        .filter(|tag| !tag.is_empty() && value["draft"] != true)
        .map(str::to_owned);
    let latest_commit = latest.as_ref().and_then(|_| release_commit(&value));
    Checked {
        latest,
        latest_commit,
        update: parse_release(&value, current),
    }
}

/// Never offer an old single-executable release to a bundled installation.
fn parse_release(value: &serde_json::Value, current: &str) -> Option<Available> {
    let version = value["tag_name"].as_str()?;
    if value["draft"].as_bool().unwrap_or(false) || !is_newer(version, current) {
        return None;
    }
    let asset = value["assets"].as_array()?.iter().find(|asset| {
        asset["name"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(ASSET))
    })?;
    let url = asset["browser_download_url"].as_str()?;
    let digest = asset["digest"].as_str()?.strip_prefix("sha256:")?;
    if !url.starts_with("https://github.com/kimberlite22/tachyon/releases/download/")
        || digest.len() != 64
        || !digest.bytes().all(|c| c.is_ascii_hexdigit())
    {
        return None;
    }
    Some(Available {
        version: version.into(),
        commit: release_commit(value),
        url: url.into(),
        sha256: digest.to_ascii_lowercase(),
    })
}

pub fn check(current: &str) -> Result<Checked, String> {
    let body = crate::net::get(RELEASES_API, "application/vnd.github+json", 4 * 1024 * 1024)?;
    Ok(parse_checked(&String::from_utf8_lossy(&body), current))
}

#[cfg(not(windows))]
pub fn download(release: &Available, _data_dir: &Path) -> Result<(), String> {
    Err(format!(
        "Install the new desktop bundle from {}",
        release.url
    ))
}

// Publish the archive and version together by switching one marker between
// two fixed slots. A digest-only marker from an older build selects ASSET.
const ALTERNATE: &str = "pending-bundle.zip";

fn slot(record: &str) -> &'static str {
    match record.lines().nth(1) {
        Some("alternate") => ALTERNATE,
        _ => ASSET,
    }
}

pub fn pending_version(data_dir: &Path) -> Option<String> {
    let dir = data_dir.join("update");
    let record = std::fs::read_to_string(dir.join("ready.sha256")).ok()?;
    let digest = record.lines().next()?;
    if digest.len() != 64
        || !digest.bytes().all(|c| c.is_ascii_hexdigit())
        || !dir.join(slot(&record)).is_file()
    {
        return None;
    }
    Some(
        record
            .lines()
            .nth(2)
            .filter(|s| !s.is_empty())
            .unwrap_or("unknown")
            .to_owned(),
    )
}

#[cfg(windows)]
pub use windows_bundle::{apply_staged, download, Applied};

#[cfg(windows)]
mod windows_bundle {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::{
        fs,
        io::{self, Read, Seek},
        path::PathBuf,
    };

    const MAX_ARCHIVE: usize = 300 * 1024 * 1024;
    const MAX_EXPANDED: u64 = 700 * 1024 * 1024;

    fn files() -> impl Iterator<Item = &'static str> {
        include_str!("../assets/windows-runtime.txt")
            .lines()
            .chain(["SHA256SUMS.txt"])
    }

    fn verify(file: &mut fs::File, expected: &str) -> io::Result<()> {
        file.rewind()?;
        let mut hash = Sha256::new();
        io::copy(file, &mut hash)?;
        if format!("{:x}", hash.finalize()) != expected {
            return Err(io::Error::other("Update SHA-256 mismatch"));
        }
        file.rewind()
    }

    // Stream the archive to disk. A Chromium update should never need its
    // compressed or expanded size in extra resident memory.
    pub fn download(release: &Available, data_dir: &Path) -> Result<(), String> {
        let dir = data_dir.join("update");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(|e| e.to_string())?;
        crate::net::get_into(
            &release.url,
            "application/octet-stream",
            MAX_ARCHIVE,
            temp.as_file_mut(),
        )?;
        verify(temp.as_file_mut(), &release.sha256).map_err(|e| e.to_string())?;
        publish(&dir, temp, &release.sha256, &release.version).map_err(|e| e.to_string())
    }

    fn publish(
        dir: &Path,
        temp: tempfile::NamedTempFile,
        digest: &str,
        version: &str,
    ) -> io::Result<()> {
        use std::io::Write;
        let marker = dir.join("ready.sha256");
        // Only the slot matters here. Corrupt text cannot authorize an install,
        // but must not prevent a verified replacement from being published.
        let prior = match fs::read(&marker) {
            Ok(record) => Some(slot(&String::from_utf8_lossy(&record))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let (target, key) = if prior == Some(ASSET) {
            (ALTERNATE, "alternate")
        } else {
            (ASSET, "primary")
        };
        let mut record = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(record, "{digest}\n{key}\n{version}")?;
        record.as_file().sync_all()?;
        temp.as_file().sync_all()?;
        let path = dir.join(target);
        drop(temp.persist(&path)?);
        if let Err(e) = record.persist(marker) {
            let _ = fs::remove_file(path);
            return Err(e.error);
        }
        if let Some(old) = prior {
            let _ = fs::remove_file(dir.join(old));
        }
        Ok(())
    }

    #[derive(Debug, PartialEq)]
    pub enum Applied {
        Nothing,
        Replaced,
        Failed(String),
    }

    fn extract(mut archive: fs::File, digest: &str, dest: &Path) -> io::Result<()> {
        verify(&mut archive, digest)?;
        let mut zip = zip::ZipArchive::new(archive)?;
        let mut budget = MAX_EXPANDED;
        // Only literal paths from our own package manifest become filesystem paths.
        for name in files() {
            let path = dest.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            let entry = zip.by_name(name)?;
            let size = entry.size();
            if size == 0 || size > budget || !entry.is_file() {
                return Err(io::Error::other(format!("Invalid update file: {name}")));
            }
            let mut out = fs::File::create_new(path)?;
            if io::copy(&mut entry.take(size + 1), &mut out)? != size {
                return Err(io::Error::other(format!("Truncated update file: {name}")));
            }
            budget -= size;
        }
        Ok(())
    }

    fn install(bin: &Path, incoming: &Path, backup: &Path) -> io::Result<()> {
        let mut moved: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
        let result = (|| {
            for name in files() {
                let target = bin.join(name);
                let old = backup.join(name);
                fs::create_dir_all(target.parent().unwrap())?;
                let retired = if target.try_exists()? {
                    if !target.is_file() || old.try_exists()? {
                        return Err(io::Error::other(format!("Cannot replace {name}")));
                    }
                    fs::create_dir_all(old.parent().unwrap())?;
                    fs::rename(&target, &old)?;
                    Some(old)
                } else {
                    None
                };
                moved.push((target.clone(), retired));
                fs::rename(incoming.join(name), target)?;
            }
            Ok(())
        })();
        if result.is_err() {
            for (target, old) in moved.into_iter().rev() {
                if target.is_file() {
                    fs::remove_file(&target)?;
                }
                if let Some(old) = old {
                    fs::rename(old, target)?;
                }
            }
        }
        result
    }

    pub fn apply_staged(data_dir: &Path, exe: &Path) -> Applied {
        let Some(bin) = exe.parent() else {
            return Applied::Nothing;
        };
        let dir = data_dir.join("update");
        let marker = dir.join("ready.sha256");
        let backup = bin.join(".tachyon-previous");
        let done = backup.join("complete");
        // Mapped Windows DLLs can be renamed, but deleting them has to wait
        // until the prior process has exited. Never remove an incomplete backup.
        if done.is_file() {
            for name in files() {
                let _ = fs::remove_file(backup.join(name));
            }
            if files().all(|name| !backup.join(name).exists()) {
                let _ = fs::remove_file(done);
            }
        }
        if !marker.is_file() {
            return Applied::Nothing;
        }
        let result = (|| -> io::Result<()> {
            let record = fs::read_to_string(&marker)?;
            let archive = dir.join(slot(&record));
            let digest = record.lines().next().unwrap_or_default();
            let incoming = tempfile::tempdir_in(bin)?;
            extract(fs::File::open(&archive)?, digest, incoming.path())?;
            fs::remove_file(&marker)?;
            install(bin, incoming.path(), &backup)?;
            let _ = fs::write(backup.join("complete"), []);
            Ok(())
        })();
        if let Err(e) = fs::remove_file(marker) {
            if e.kind() != io::ErrorKind::NotFound {
                // A locked marker can still reference either archive.
                return Applied::Failed(format!("Could not clear the staged update marker: {e}"));
            }
        }
        let _ = fs::remove_file(dir.join(ASSET));
        let _ = fs::remove_file(dir.join(ALTERNATE));
        match result {
            Ok(()) => Applied::Replaced,
            Err(e) => Applied::Failed(e.to_string()),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn corrupt_marker_fails_once_and_does_not_block_a_new_download() {
            let root = tempfile::tempdir().unwrap();
            let exe = root.path().join("tachyon.exe");
            let dir = root.path().join("update");
            fs::create_dir(&dir).unwrap();
            let marker = dir.join("ready.sha256");
            fs::write(&exe, b"installed").unwrap();
            fs::write(&marker, [0xff, 0xfe]).unwrap();
            fs::write(dir.join(ASSET), b"stale").unwrap();
            fs::write(dir.join(ALTERNATE), b"other").unwrap();
            assert!(matches!(
                apply_staged(root.path(), &exe),
                Applied::Failed(_)
            ));
            assert!(!marker.exists());
            assert!(!dir.join(ASSET).exists());
            assert!(!dir.join(ALTERNATE).exists());
            assert_eq!(fs::read(&exe).unwrap(), b"installed");
            assert_eq!(apply_staged(root.path(), &exe), Applied::Nothing);

            // A marker can also become corrupt after startup, before a refresh.
            fs::write(&marker, [0xff, 0xfe]).unwrap();
            let file = tempfile::NamedTempFile::new_in(&dir).unwrap();
            fs::write(file.path(), b"replacement").unwrap();
            let digest = format!("{:x}", Sha256::digest(b"replacement"));
            publish(&dir, file, &digest, "v2").unwrap();
            assert_eq!(pending_version(root.path()).as_deref(), Some("v2"));
            let record = fs::read_to_string(marker).unwrap();
            verify(
                &mut fs::File::open(dir.join(slot(&record))).unwrap(),
                &digest,
            )
            .unwrap();
        }

        #[test]
        fn refreshing_a_legacy_download_publishes_only_complete_pairs() {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("update");
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("ready.sha256"), "0".repeat(64)).unwrap();
            assert_eq!(pending_version(root.path()), None);
            fs::write(dir.join(ASSET), b"legacy").unwrap();
            assert_eq!(pending_version(root.path()).as_deref(), Some("unknown"));
            // A failed persist must leave the active slot and marker intact.
            fs::create_dir(dir.join(ALTERNATE)).unwrap();
            let stage = || tempfile::NamedTempFile::new_in(&dir).unwrap();
            assert!(publish(&dir, stage(), &"1".repeat(64), "v2").is_err());
            assert_eq!(fs::read(dir.join(ASSET)).unwrap(), b"legacy");
            fs::remove_dir(dir.join(ALTERNATE)).unwrap();
            for (name, version) in [(ALTERNATE, "v2"), (ASSET, "v3")] {
                let file = stage();
                fs::write(file.path(), version).unwrap();
                let digest = format!("{:x}", Sha256::digest(version.as_bytes()));
                publish(&dir, file, &digest, version).unwrap();
                assert_eq!(pending_version(root.path()).as_deref(), Some(version));
                verify(&mut fs::File::open(dir.join(name)).unwrap(), &digest).unwrap();
            }
            assert!(!dir.join(ALTERNATE).exists());
        }

        #[test]
        fn a_complete_verified_bundle_replaces_the_app_and_runtime() {
            use std::io::Write;
            let root = tempfile::tempdir().unwrap();
            let exe = root.path().join("tachyon.exe");
            let dir = root.path().join("update");
            fs::create_dir(&dir).unwrap();
            fs::write(&exe, b"old launcher").unwrap();
            let mut writer = zip::ZipWriter::new(fs::File::create(dir.join(ASSET)).unwrap());
            for name in files() {
                writer
                    .start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(b"new").unwrap();
            }
            drop(writer.finish().unwrap());
            let digest = Sha256::digest(fs::read(dir.join(ASSET)).unwrap());
            fs::write(dir.join("ready.sha256"), format!("{digest:x}")).unwrap();
            assert_eq!(apply_staged(root.path(), &exe), Applied::Replaced);
            for name in files() {
                assert_eq!(fs::read(root.path().join(name)).unwrap(), b"new");
            }
            assert_eq!(apply_staged(root.path(), &exe), Applied::Nothing);
            assert!(!root.path().join(".tachyon-previous/tachyon.exe").exists());
        }

        #[test]
        fn a_partial_install_rolls_back_the_previous_files() {
            let root = tempfile::tempdir().unwrap();
            let bin = root.path();
            let next = bin.join("next");
            fs::create_dir(&next).unwrap();
            fs::write(bin.join("tachyon.exe"), b"old launcher").unwrap();
            fs::write(bin.join("tachyon.dll"), b"old code").unwrap();
            fs::write(next.join("tachyon.exe"), b"new launcher").unwrap();
            assert!(install(bin, &next, &bin.join("backup")).is_err());
            assert_eq!(fs::read(bin.join("tachyon.exe")).unwrap(), b"old launcher");
            assert_eq!(fs::read(bin.join("tachyon.dll")).unwrap(), b"old code");
        }

        #[test]
        fn mismatched_download_is_rejected_before_swapping_any_file() {
            let root = tempfile::tempdir().unwrap();
            let exe = root.path().join("tachyon.exe");
            let dir = root.path().join("update");
            fs::create_dir(&dir).unwrap();
            fs::write(&exe, b"current").unwrap();
            fs::write(dir.join(ASSET), b"bad").unwrap();
            fs::write(dir.join("ready.sha256"), "0".repeat(64)).unwrap();
            assert!(matches!(
                apply_staged(root.path(), &exe),
                Applied::Failed(_)
            ));
            assert_eq!(fs::read(&exe).unwrap(), b"current");
            assert_eq!(apply_staged(root.path(), &exe), Applied::Nothing);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering() {
        assert!(is_newer("v0.2.0", "0.1.0"));
        assert!(is_newer("0.1.1", "0.1.0"));
        assert!(is_newer("1.0.0", "0.9.9"));
        assert!(is_newer("v0.2", "0.1.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        // Builds of main carry their run number as a fourth part.
        assert!(is_newer("v0.1.0.58", "0.1.0.57"));
        assert!(is_newer("v0.1.0.26", "0.1.0"));
        assert!(!is_newer("v0.1.0.57", "0.1.0.57"));
        assert!(!is_newer("v0.1.0.9", "0.1.0.10"));
        assert!(is_newer("v0.2.0", "0.1.0.57"));
        // Garbage never counts as an upgrade.
        assert!(!is_newer("", "0.1.0"));
        assert!(!is_newer("latest", "0.1.0"));
    }

    fn release() -> serde_json::Value {
        serde_json::json!({"tag_name": "v0.3.0", "target_commitish": "0123456789abcdef0123456789abcdef01234567", "draft": false, "assets": [{
            "name": ASSET,
            "browser_download_url": format!("https://github.com/kimberlite22/tachyon/releases/download/v0.3.0/{ASSET}"),
            "digest": format!("sha256:{}", "a".repeat(64))
        }]})
    }

    #[test]
    fn chooses_only_a_newer_matching_bundle() {
        let mut r = release();
        let found = parse_release(&r, "0.1.0").unwrap();
        assert_eq!(found.version, "v0.3.0");
        assert_eq!(
            found.commit.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(found.sha256, "a".repeat(64));
        r["target_commitish"] = "main".into();
        assert_eq!(parse_release(&r, "0.1.0").unwrap().commit, None);
        assert!(parse_release(&r, "0.3.0").is_none());
        r["assets"][0]["name"] = "tachyon.exe".into();
        assert!(parse_release(&r, "0.1.0").is_none());
    }

    #[test]
    fn rejects_drafts_and_missing_checksums() {
        let mut r = release();
        r["draft"] = true.into();
        assert!(parse_release(&r, "0.1.0").is_none());
        r["draft"] = false.into();
        r["assets"][0]["digest"] = serde_json::Value::Null;
        assert!(parse_release(&r, "0.1.0").is_none());
    }

    #[test]
    fn a_check_keeps_the_newest_tag_even_when_it_is_not_newer() {
        let r = release().to_string();
        let newer = parse_checked(&r, "0.1.0");
        assert_eq!(newer.latest.as_deref(), Some("v0.3.0"));
        assert_eq!(
            newer.latest_commit.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert_eq!(newer.update.unwrap().version, "v0.3.0");
        let same = parse_checked(&r, "0.3.0");
        assert_eq!(same.latest.as_deref(), Some("v0.3.0"));
        assert_eq!(
            same.latest_commit.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        assert!(same.update.is_none());
        let mut draft = release();
        draft["draft"] = true.into();
        assert_eq!(parse_checked(&draft.to_string(), "0.1.0").latest, None);
        assert_eq!(
            parse_checked("not json", "0.1.0"),
            Checked {
                latest: None,
                latest_commit: None,
                update: None
            }
        );
    }
}
