//! Aries auto-update.
//!
//! Flow: [`Updater::check`] downloads the signed manifest, verifies it with
//! the ed25519 key built into this binary, downloads the archive for this
//! target, checks its SHA-256 and unpacks it into a staging folder. The swap
//! happens on [`Updater::install_and_relaunch`] or at the next quit through
//! [`Updater::apply_staged`]; the running binary is replaced by an atomic
//! rename, which Linux allows while it runs.
//!
//! Checks before anything is installed: the manifest signature, the manifest
//! expiry, a version that does not go down (neither below the running version
//! nor below the newest manifest ever accepted), the archive SHA-256 and the
//! archive's own ed25519 signature. The swap keeps the replaced version for
//! [`Updater::rollback`].
//!
//! The release key is compiled in from `update_public_key.b64` in this crate
//! (written by `scripts/release/gen-update-key.sh`), or from
//! `ARIES_UPDATE_PUBLIC_KEY=<base64 32-byte ed25519 key>` at build time. The
//! file ships empty. Without a key the updater reports `unavailable`: Aries
//! never installs unsigned code.

pub mod manifest;
mod transfer;

pub use transfer::{fetch_bytes, now_secs};

use std::fs;
use std::path::{Path, PathBuf};

use manifest::{Manifest, is_newer};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// Where manifests are looked up, in order. Both serve `manifest.json` and
/// `manifest.json.sig` side by side.
pub const MANIFEST_BASES: [&str; 2] = [
    "https://adrient.com/aries/update",
    "https://github.com/Adrient-tech/Aries/releases/latest/download",
];

/// The release public key compiled into this build, base64. Empty until the
/// owner runs `scripts/release/gen-update-key.sh`.
const EMBEDDED_PUBLIC_KEY: &str = include_str!("../update_public_key.b64");

/// The compiled-in release key: the build-time `ARIES_UPDATE_PUBLIC_KEY`
/// value when set, else the `update_public_key.b64` slot. `None` while both
/// are empty or malformed. Also used to verify the revocation list.
pub fn embedded_public_key() -> Option<String> {
    let key = option_env!("ARIES_UPDATE_PUBLIC_KEY")
        .filter(|k| !k.trim().is_empty())
        .unwrap_or(EMBEDDED_PUBLIC_KEY)
        .trim();
    (!key.is_empty() && manifest::decode_public_key(key).is_ok()).then(|| key.to_owned())
}

/// Largest archive accepted.
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// The target triple this build runs on, as used in manifests.
pub fn current_target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("x86_64-unknown-linux-gnu"),
        ("linux", "aarch64") => Some("aarch64-unknown-linux-gnu"),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// No signing key in this build, or an unsupported platform.
    Unavailable(String),
    Idle,
    Checking,
    UpToDate,
    Downloading,
    /// Unpacked and waiting for a restart.
    Ready { version: String },
    /// A newer version exists but this install cannot replace itself
    /// (for example a package-manager install in `/usr`).
    ManualInstall { version: String },
    Installing,
    Failed(String),
}

impl State {
    /// The shape the upstream UI's pages read as `UpdateStatus`.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Unavailable(_) => json!({ "state": "unavailable" }),
            Self::Idle => json!({ "state": "idle" }),
            Self::Checking => json!({ "state": "checking" }),
            Self::UpToDate => json!({ "state": "upToDate" }),
            Self::Downloading => json!({ "state": "downloading" }),
            Self::Ready { version } => {
                json!({ "state": "ready", "version": version, "retry_reason": null })
            }
            Self::ManualInstall { version } => {
                json!({ "state": "manualInstall", "version": version })
            }
            Self::Installing => json!({ "state": "installing" }),
            Self::Failed(_) => json!({ "state": "failed" }),
        }
    }
}

/// Written next to a staged update, and again as `applied.json` after the swap.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Staged {
    version: String,
    notes: Vec<String>,
    /// SHA-256 of the unpacked binary, checked again right before the swap.
    #[serde(default)]
    binary_sha256: String,
}

/// Rollback protection, kept in `state.json` under the updates folder.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Memory {
    /// Newest manifest version ever accepted. Older manifests are refused.
    #[serde(default)]
    highest_version: String,
    /// A version the owner rolled back from; not offered again.
    #[serde(default)]
    rejected_version: String,
    /// Version that was running before the last install.
    #[serde(default)]
    previous_version: String,
}

pub struct Updater {
    current_version: String,
    public_key: Option<String>,
    root: PathBuf,
    state: Mutex<State>,
    /// Serializes check and install so only one runs.
    busy: Mutex<()>,
}

impl Updater {
    /// `root` is a private folder for staged updates (for example
    /// `~/.local/share/aries/updates`). `public_key` is the base64 release key.
    pub fn new(current_version: &str, root: PathBuf, public_key: Option<String>) -> Self {
        let public_key = public_key.filter(|k| !k.trim().is_empty());
        let state = match (&public_key, current_target()) {
            (Some(key), _) if manifest::decode_public_key(key).is_err() => {
                State::Unavailable("the update signing key in this build is malformed".to_owned())
            }
            (None, _) => State::Unavailable("this build has no update signing key".to_owned()),
            (_, None) => {
                State::Unavailable("updates are not supported on this platform".to_owned())
            }
            _ => State::Idle,
        };
        let updater = Self {
            current_version: current_version.to_owned(),
            public_key,
            root,
            state: Mutex::new(state),
            busy: Mutex::new(()),
        };
        updater.adopt_staged();
        updater
    }

    pub fn state(&self) -> State {
        self.state.lock().clone()
    }

    /// Plain reason for `Unavailable` or `Failed`, for logs.
    pub fn reason(&self) -> Option<String> {
        match self.state() {
            State::Unavailable(r) | State::Failed(r) => Some(r),
            _ => None,
        }
    }

    /// What the running release brought, when it arrived as an update.
    pub fn highlights(&self) -> Option<(String, Vec<String>)> {
        let text = fs::read_to_string(self.root.join("applied.json")).ok()?;
        let applied: Staged = serde_json::from_str(&text).ok()?;
        (applied.version == self.current_version).then_some((applied.version, applied.notes))
    }

    /// Checks for a newer release and stages it. Blocks until done (the page
    /// polls [`state`](Self::state) meanwhile). A running check or a staged
    /// update is reported as is.
    pub fn check(&self) -> State {
        if matches!(
            self.state(),
            State::Unavailable(_) | State::Ready { .. } | State::Installing
        ) {
            return self.state();
        }
        let Some(_guard) = self.busy.try_lock() else {
            return self.state();
        };
        self.set(State::Checking);
        let next = match self.check_inner() {
            Ok(state) => state,
            Err(error) => State::Failed(error),
        };
        self.set(next);
        self.state()
    }

    fn check_inner(&self) -> Result<State, String> {
        let key = self.public_key.as_deref().ok_or("no update key")?;
        let target = current_target().ok_or("unsupported platform")?;
        let manifest = transfer::fetch_manifest(key)?;
        let mut memory = self.memory();
        // A signed manifest older than the running version, or older than one
        // already accepted, is a replay of a superseded release.
        if is_newer(&self.current_version, &manifest.version)
            || (!memory.highest_version.is_empty()
                && is_newer(&memory.highest_version, &manifest.version))
        {
            return Err(format!(
                "manifest version {} is older than a version already seen; refusing the downgrade",
                manifest.version
            ));
        }
        if is_newer(&manifest.version, &memory.highest_version) || memory.highest_version.is_empty() {
            memory.highest_version = manifest.version.clone();
            self.save_memory(&memory);
        }
        if !is_newer(&manifest.version, &self.current_version)
            || memory.rejected_version == manifest.version
        {
            return Ok(State::UpToDate);
        }
        let asset = manifest
            .assets
            .get(target)
            .ok_or_else(|| format!("release {} has no build for {target}", manifest.version))?;
        if !asset.url.starts_with("https://") {
            return Err("archive address is not https".to_owned());
        }
        if asset.size == 0 || asset.size > MAX_ARCHIVE_BYTES {
            return Err("archive size is out of range".to_owned());
        }
        let version = manifest.version.clone();
        if !self.can_replace_self() {
            return Ok(State::ManualInstall { version });
        }
        self.set(State::Downloading);
        self.download_and_stage(&manifest, target, asset)?;
        Ok(State::Ready { version })
    }

    fn download_and_stage(
        &self,
        manifest: &Manifest,
        target: &str,
        asset: &manifest::Asset,
    ) -> Result<(), String> {
        let key = self.public_key.as_deref().ok_or("no update key")?;
        // The package signature is checked before a byte is downloaded.
        manifest::verify_package(target, &manifest.version, asset, key)?;
        // The version becomes a folder name: letters, digits, dots and dashes only.
        if !manifest
            .version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        {
            return Err("manifest version has unexpected characters".to_owned());
        }
        let dir = self.root.join(&manifest.version);
        let work = self.root.join(format!("{}.work", manifest.version));
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).map_err(|e| e.to_string())?;
        let archive = work.join("aries.tar.gz");
        let digest_hex = transfer::download(&asset.url, &archive, asset.size)?;
        if !digest_hex.eq_ignore_ascii_case(&asset.sha256) {
            let _ = fs::remove_dir_all(&work);
            return Err("archive checksum does not match the signed manifest".to_owned());
        }
        let unpacked = work.join("unpacked");
        fs::create_dir_all(&unpacked).map_err(|e| e.to_string())?;
        transfer::extract(&archive, &unpacked)?;
        if !unpacked.join("aries").is_file() {
            let _ = fs::remove_dir_all(&work);
            return Err("archive has no aries binary".to_owned());
        }
        let _ = fs::remove_file(&archive);
        let staged = Staged {
            version: manifest.version.clone(),
            notes: manifest.notes.clone(),
            binary_sha256: transfer::file_sha256(&unpacked.join("aries"))?,
        };
        fs::write(
            unpacked.join("staged.json"),
            serde_json::to_vec(&staged).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let _ = fs::remove_dir_all(&dir);
        fs::rename(&unpacked, &dir).map_err(|e| e.to_string())?;
        let _ = fs::remove_dir_all(&work);
        Ok(())
    }

    /// Finds an update unpacked by an earlier run and offers it again.
    fn adopt_staged(&self) {
        if !matches!(self.state(), State::Idle) {
            return;
        }
        if let Some((version, _)) = self.newest_staged() {
            self.set(State::Ready { version });
        }
    }

    fn newest_staged(&self) -> Option<(String, PathBuf)> {
        let mut best: Option<(String, PathBuf)> = None;
        for entry in fs::read_dir(&self.root).ok()?.flatten() {
            let dir = entry.path();
            let Ok(text) = fs::read_to_string(dir.join("staged.json")) else {
                continue;
            };
            let Ok(staged) = serde_json::from_str::<Staged>(&text) else {
                continue;
            };
            if !dir.join("aries").is_file() || !is_newer(&staged.version, &self.current_version) {
                continue;
            }
            if best.as_ref().is_none_or(|(v, _)| is_newer(&staged.version, v)) {
                best = Some((staged.version, dir));
            }
        }
        best
    }

    /// True when the running binary's folder is writable by this user.
    fn can_replace_self(&self) -> bool {
        let Ok(exe) = transfer::current_exe_path() else {
            return false;
        };
        let Some(parent) = exe.parent() else {
            return false;
        };
        let probe = parent.join(".aries-update-probe");
        let ok = fs::File::create(&probe).is_ok();
        let _ = fs::remove_file(&probe);
        ok
    }

    /// Swaps in the staged update without starting it. Call at normal quit so
    /// the next launch runs the new version. `resources_dir` is the install's
    /// `resources` folder, replaced when the update carries one.
    pub fn apply_staged(&self, resources_dir: Option<&Path>) -> Result<Option<String>, String> {
        let Some((version, dir)) = self.newest_staged() else {
            return Ok(None);
        };
        // Nothing installs without a valid release key in this build.
        if self.public_key.is_none() || matches!(self.state(), State::Unavailable(_)) {
            return Err("this build has no valid update signing key".to_owned());
        }
        let _guard = self.busy.lock();
        self.set(State::Installing);
        if let Err(error) = self.verify_staged(&dir) {
            let _ = fs::remove_dir_all(&dir);
            self.set(State::Failed(error.clone()));
            return Err(error);
        }
        match transfer::swap(&dir, resources_dir) {
            Ok(()) => {
                let mut memory = self.memory();
                memory.previous_version = self.current_version.clone();
                self.save_memory(&memory);
                if let Ok(text) = fs::read_to_string(dir.join("staged.json")) {
                    let _ = fs::write(self.root.join("applied.json"), text);
                }
                let _ = fs::remove_dir_all(&dir);
                self.set(State::UpToDate);
                Ok(Some(version))
            }
            Err(error) => {
                self.set(State::Failed(error.clone()));
                Err(error)
            }
        }
    }

    /// The staged binary must still be the one that was unpacked from the
    /// verified archive, and the version must not be a downgrade.
    fn verify_staged(&self, dir: &Path) -> Result<(), String> {
        let text = fs::read_to_string(dir.join("staged.json")).map_err(|e| e.to_string())?;
        let staged: Staged = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if !is_newer(&staged.version, &self.current_version) {
            return Err("staged update is not newer than the running version".to_owned());
        }
        let actual = transfer::file_sha256(&dir.join("aries"))?;
        if staged.binary_sha256.is_empty() || !actual.eq_ignore_ascii_case(&staged.binary_sha256) {
            return Err("staged binary changed after it was verified".to_owned());
        }
        Ok(())
    }

    /// True when the previous version is still kept next to this install.
    pub fn can_rollback(&self) -> bool {
        transfer::has_previous()
    }

    /// Puts the version kept from before the last update back in place, and
    /// stops offering the version that was replaced. Takes effect on the next
    /// start.
    pub fn rollback(&self, resources_dir: Option<&Path>) -> Result<(), String> {
        let _guard = self.busy.lock();
        transfer::rollback(resources_dir)?;
        let mut memory = self.memory();
        memory.rejected_version = self.current_version.clone();
        self.save_memory(&memory);
        let _ = fs::remove_file(self.root.join("applied.json"));
        Ok(())
    }

    fn memory(&self) -> Memory {
        fs::read_to_string(self.root.join("state.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Written to a temp file then renamed, so a crash keeps the old file.
    fn save_memory(&self, memory: &Memory) {
        let Ok(bytes) = serde_json::to_vec(memory) else {
            return;
        };
        let tmp = self.root.join("state.json.tmp");
        if fs::write(&tmp, bytes).is_ok() {
            let _ = fs::rename(&tmp, self.root.join("state.json"));
        }
    }

    /// Swaps in the staged update, then starts the new binary shortly after
    /// this process exits. The caller must quit the app right after `Ok`.
    pub fn install_and_relaunch(&self, resources_dir: Option<&Path>) -> Result<(), String> {
        match self.apply_staged(resources_dir)? {
            Some(_) => transfer::relaunch_self(),
            None => Err("no update is waiting".to_owned()),
        }
    }

    fn set(&self, state: State) {
        *self.state.lock() = state;
    }
}

/// Starts this program again after a short pause (see [`transfer::relaunch_self`]).
pub use transfer::relaunch_self;

#[cfg(test)]
mod tests {
    use super::*;

    /// 32 zero bytes, base64: a well-formed key that never signed anything.
    const TEST_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    #[test]
    fn malformed_key_means_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let updater = Updater::new("0.1.0", dir.path().to_owned(), Some("AAAA".to_owned()));
        assert!(matches!(updater.state(), State::Unavailable(_)));
    }

    #[test]
    fn staged_binary_tampering_is_caught() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("0.2.0");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("aries"), b"x").unwrap();
        let sha = transfer::file_sha256(&staged.join("aries")).unwrap();
        let text = format!(r#"{{"version":"0.2.0","notes":[],"binary_sha256":"{sha}"}}"#);
        fs::write(staged.join("staged.json"), text).unwrap();
        let updater = Updater::new("0.1.0", dir.path().to_owned(), Some(TEST_KEY.to_owned()));
        assert!(updater.verify_staged(&staged).is_ok());
        fs::write(staged.join("aries"), b"y").unwrap();
        assert!(updater.verify_staged(&staged).is_err());
    }

    #[test]
    fn no_key_means_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let updater = Updater::new("0.1.0", dir.path().to_owned(), None);
        assert!(matches!(updater.state(), State::Unavailable(_)));
        assert_eq!(updater.state().to_json()["state"], "unavailable");
        assert!(matches!(updater.check(), State::Unavailable(_)));
    }

    #[test]
    fn adopts_staged_update() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("0.2.0");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("aries"), b"x").unwrap();
        fs::write(staged.join("staged.json"), br#"{"version":"0.2.0","notes":["a"]}"#).unwrap();
        let updater = Updater::new("0.1.0", dir.path().to_owned(), Some(TEST_KEY.to_owned()));
        if current_target().is_some() {
            assert_eq!(updater.state(), State::Ready { version: "0.2.0".to_owned() });
        }
    }
}
