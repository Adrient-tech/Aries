//! Network, unpacking and file swapping for the updater.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ring::digest;

use crate::MANIFEST_BASES;
use crate::manifest::{Manifest, verify_and_parse};

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

const MAX_MANIFEST_BYTES: usize = 256 * 1024;

/// The running binary's path. After a swap Linux appends " (deleted)".
pub fn current_exe_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let text = exe.to_string_lossy();
    Ok(match text.strip_suffix(" (deleted)") {
        Some(clean) => PathBuf::from(clean),
        None => exe,
    })
}

/// Name of the kept previous binary, next to the running one.
const PREVIOUS_BINARY: &str = ".aries.prev";
/// Name of the kept previous resources folder, next to the live one.
const PREVIOUS_RESOURCES: &str = ".resources.prev";

fn sync_dir(dir: &Path) {
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

/// SHA-256 hex of a file.
pub fn file_sha256(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hash.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// Replaces resources (if carried) then the binary, undoing the first when the
/// second fails. The new binary is written and synced beside the old one, and
/// one `rename` puts it in place, so a crash leaves either the old or the new
/// file, never a partial one. The replaced binary (and resources folder) stay
/// next to the install as `.aries.prev` and `.resources.prev` for
/// [`rollback`].
pub fn swap(staged: &Path, resources_dir: Option<&Path>) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let exe = current_exe_path()?;
    let parent = exe.parent().ok_or("binary has no folder")?;
    let new_binary = parent.join(".aries.new");
    let _ = fs::remove_file(&new_binary);
    fs::copy(staged.join("aries"), &new_binary)
        .map_err(|e| format!("cannot write new binary: {e}"))?;
    fs::set_permissions(&new_binary, fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;
    fs::File::open(&new_binary)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("cannot flush new binary: {e}"))?;

    // Keep the running binary: a hard link survives the rename below; copy
    // when linking is not possible.
    let previous = parent.join(PREVIOUS_BINARY);
    let _ = fs::remove_file(&previous);
    if fs::hard_link(&exe, &previous).is_err() {
        fs::copy(&exe, &previous).map_err(|e| {
            let _ = fs::remove_file(&new_binary);
            format!("cannot keep the old binary: {e}")
        })?;
    }

    let mut backup: Option<(PathBuf, PathBuf)> = None;
    if let (Some(target), true) = (resources_dir, staged.join("resources").is_dir()) {
        let parent = target.parent().ok_or("resources folder has no parent")?;
        let fresh = parent.join(".resources.new");
        let old = parent.join(PREVIOUS_RESOURCES);
        let _ = fs::remove_dir_all(&fresh);
        let _ = fs::remove_dir_all(&old);
        if let Err(e) = copy_dir(&staged.join("resources"), &fresh) {
            let _ = fs::remove_dir_all(&fresh);
            let _ = fs::remove_file(&new_binary);
            return Err(e);
        }
        fs::rename(target, &old).map_err(|e| format!("cannot move old resources: {e}"))?;
        if let Err(e) = fs::rename(&fresh, target) {
            let _ = fs::rename(&old, target);
            let _ = fs::remove_file(&new_binary);
            return Err(format!("cannot install resources: {e}"));
        }
        backup = Some((target.to_owned(), old));
    }
    if let Err(e) = fs::rename(&new_binary, &exe) {
        let _ = fs::remove_file(&new_binary);
        if let Some((target, old)) = backup {
            let _ = fs::remove_dir_all(&target);
            let _ = fs::rename(&old, &target);
        }
        return Err(format!("cannot replace binary: {e}"));
    }
    sync_dir(parent);
    Ok(())
}

/// True when a previous install is kept.
pub fn has_previous() -> bool {
    current_exe_path()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join(PREVIOUS_BINARY)))
        .is_some_and(|p| p.is_file())
}

/// Puts the kept previous binary (and resources) back. Both moves are
/// renames; the install that was replaced is discarded.
pub fn rollback(resources_dir: Option<&Path>) -> Result<(), String> {
    let exe = current_exe_path()?;
    let parent = exe.parent().ok_or("binary has no folder")?;
    let previous = parent.join(PREVIOUS_BINARY);
    if !previous.is_file() {
        return Err("no previous version is kept".to_owned());
    }
    if let Some(target) = resources_dir {
        let target_parent = target.parent().ok_or("resources folder has no parent")?;
        let old = target_parent.join(PREVIOUS_RESOURCES);
        if old.is_dir() {
            let current = target_parent.join(".resources.rolled-back");
            let _ = fs::remove_dir_all(&current);
            fs::rename(target, &current).map_err(|e| format!("cannot move resources: {e}"))?;
            if let Err(e) = fs::rename(&old, target) {
                let _ = fs::rename(&current, target);
                return Err(format!("cannot restore resources: {e}"));
            }
            let _ = fs::remove_dir_all(&current);
        }
    }
    fs::rename(&previous, &exe).map_err(|e| format!("cannot restore binary: {e}"))?;
    sync_dir(parent);
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(from).map_err(|e| e.to_string())?.flatten() {
        let target = to.join(entry.file_name());
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target).map_err(|e| e.to_string())?;
        }
        // Symlinks are skipped: an archive must not point outside itself.
    }
    Ok(())
}

/// Starts this program again after a short pause, so the old process has
/// exited and released its profile lock. Arguments are kept.
pub fn relaunch_self() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let exe = current_exe_path()?;
    std::process::Command::new("sh")
        .arg("-c")
        .arg("sleep 1; exec \"$0\" \"$@\"")
        .arg(&exe)
        .args(std::env::args_os().skip(1))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot start Aries again: {e}"))
}

fn new_easy(url: &str) -> Result<curl::easy::Easy, String> {
    let mut easy = curl::easy::Easy::new();
    easy.url(url).map_err(|e| e.to_string())?;
    easy.follow_location(true).map_err(|e| e.to_string())?;
    easy.max_redirections(5).map_err(|e| e.to_string())?;
    easy.fail_on_error(true).map_err(|e| e.to_string())?;
    easy.connect_timeout(Duration::from_secs(15))
        .map_err(|e| e.to_string())?;
    easy.useragent(&format!("Aries-Updater/{}", env!("CARGO_PKG_VERSION")))
        .map_err(|e| e.to_string())?;
    Ok(easy)
}

pub fn fetch_bytes(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let mut easy = new_easy(url)?;
    easy.timeout(Duration::from_secs(30))
        .map_err(|e| e.to_string())?;
    let mut body = Vec::new();
    {
        let mut transfer = easy.transfer();
        transfer
            .write_function(|chunk| {
                if body.len() + chunk.len() > limit {
                    return Ok(0); // a short write aborts the transfer
                }
                body.extend_from_slice(chunk);
                Ok(chunk.len())
            })
            .map_err(|e| e.to_string())?;
        transfer.perform().map_err(|e| e.to_string())?;
    }
    let https = easy
        .effective_url()
        .ok()
        .flatten()
        .is_some_and(|u| u.starts_with("https://"));
    if !https {
        return Err("redirected away from https".to_owned());
    }
    Ok(body)
}

/// Fetches and verifies the manifest from the first source that has one with
/// a valid signature.
pub fn fetch_manifest(public_key: &str) -> Result<Manifest, String> {
    let mut last = "no update source answered".to_owned();
    for base in MANIFEST_BASES {
        let attempt = (|| {
            let body = fetch_bytes(&format!("{base}/manifest.json"), MAX_MANIFEST_BYTES)?;
            let sig = fetch_bytes(&format!("{base}/manifest.json.sig"), 4096)?;
            verify_and_parse(&body, &String::from_utf8_lossy(&sig), public_key, now_secs())
        })();
        match attempt {
            Ok(manifest) => return Ok(manifest),
            Err(error) => last = format!("{base}: {error}"),
        }
    }
    Err(last)
}

/// Downloads to `path`, returning the SHA-256 hex of what was written.
pub fn download(url: &str, path: &Path, expected: u64) -> Result<String, String> {
    let mut easy = new_easy(url)?;
    easy.timeout(Duration::from_secs(30 * 60))
        .map_err(|e| e.to_string())?;
    let mut file = fs::File::create(path).map_err(|e| e.to_string())?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut total: u64 = 0;
    {
        let mut transfer = easy.transfer();
        transfer
            .write_function(|chunk| {
                total += chunk.len() as u64;
                if total > expected || file.write_all(chunk).is_err() {
                    return Ok(0);
                }
                hash.update(chunk);
                Ok(chunk.len())
            })
            .map_err(|e| e.to_string())?;
        transfer
            .perform()
            .map_err(|e| format!("download failed: {e}"))?;
    }
    file.flush().map_err(|e| e.to_string())?;
    if total != expected {
        return Err("downloaded size differs from the manifest".to_owned());
    }
    Ok(hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Unpacks with the system `tar` after refusing absolute paths, `..` and links.
pub fn extract(archive: &Path, into: &Path) -> Result<(), String> {
    use std::process::Command;
    let listing = Command::new("tar")
        .arg("-tzvf")
        .arg(archive)
        .output()
        .map_err(|e| format!("tar is not available: {e}"))?;
    if !listing.status.success() {
        return Err("archive cannot be read".to_owned());
    }
    for line in String::from_utf8_lossy(&listing.stdout).lines() {
        // `tar -tv` lines start with the mode: `-` file, `d` folder; anything
        // else is a link or device and is refused.
        let kind = line.chars().next().unwrap_or('?');
        let name = line.split_whitespace().last().unwrap_or("");
        if !matches!(kind, '-' | 'd')
            || name.starts_with('/')
            || name.split('/').any(|part| part == "..")
        {
            return Err("archive contains an unsafe entry".to_owned());
        }
    }
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .arg("--no-same-owner")
        .status()
        .map_err(|e| e.to_string())?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| "unpacking failed".to_owned())
}
