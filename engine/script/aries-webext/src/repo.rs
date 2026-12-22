//! The extension store under the profile: staging a package for review,
//! installing it, and the per-extension settings the Extensions page edits.
//!
//! Layout under `root`:
//! * `extensions.json`: one [`Record`] per installed extension.
//! * `pkg/<id>/<version>/`: the unpacked package.
//! * `staging/<review-id>/`: a package waiting for the user's approval.
//! * `data/<id>/storage.json`: `chrome.storage` values (see [`crate::host`]).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::archive::{self, Limits};
use crate::manifest::Manifest;
use crate::{ExtensionId, crx, limits, permissions, store};

#[derive(Debug, Error)]
pub enum RepoError {
    #[error("{0}")]
    Invalid(String),
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Package(String),
    #[error("no such extension")]
    Unknown,
    #[error("this review is no longer available")]
    NoReview,
}

impl From<crx::CrxError> for RepoError {
    fn from(error: crx::CrxError) -> Self {
        Self::Package(error.to_string())
    }
}

impl From<archive::ArchiveError> for RepoError {
    fn from(error: archive::ArchiveError) -> Self {
        Self::Package(error.to_string())
    }
}

/// What the user approves before an install (matches the page's
/// `WebExtensionReview`).
#[derive(Debug, Clone, Serialize)]
pub struct Review {
    pub review_id: String,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub warnings: Vec<String>,
    pub limitations: Vec<String>,
    pub icon: Option<String>,
    pub update: bool,
    pub from_file: bool,
}

/// An installed extension.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub version: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub pinned: bool,
    /// `all`, `click` or `sites`; only meaningful when `site_scoped`.
    pub access: String,
    pub sites: Vec<String>,
    pub from_file: bool,
    pub sideloaded: bool,
    pub warnings: Vec<String>,
    pub limitations: Vec<String>,
    pub site_scoped: bool,
    pub has_options: bool,
    pub manifest_version: u8,
    /// Version of a newer package the user has not approved yet.
    pub held_update: Option<String>,
    pub error: Option<String>,
}

struct Pending {
    review: Review,
    staged: PathBuf,
}

#[derive(Default)]
struct Inner {
    records: BTreeMap<String, Record>,
    pending: HashMap<String, Pending>,
}

pub struct Repo {
    root: PathBuf,
    inner: Mutex<Inner>,
}

impl Repo {
    /// Opens the store at `root`, creating it when missing. Staging left by
    /// an earlier run is removed.
    pub fn open(root: &Path) -> Result<Self, RepoError> {
        fs::create_dir_all(root)?;
        let _ = fs::remove_dir_all(root.join("staging"));
        let records: BTreeMap<String, Record> = fs::read_to_string(root.join("extensions.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<Record>>(&text).ok())
            .map(|list| list.into_iter().map(|r| (r.id.clone(), r)).collect())
            .unwrap_or_default();
        Ok(Self {
            root: root.to_owned(),
            inner: Mutex::new(Inner {
                records,
                pending: HashMap::new(),
            }),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn save(&self, inner: &Inner) -> Result<(), RepoError> {
        let list: Vec<&Record> = inner.records.values().collect();
        let text = serde_json::to_string_pretty(&list)
            .map_err(|error| RepoError::Invalid(error.to_string()))?;
        let tmp = self.root.join("extensions.json.tmp");
        fs::write(&tmp, text)?;
        fs::rename(tmp, self.root.join("extensions.json"))?;
        Ok(())
    }

    pub fn list(&self) -> Vec<Record> {
        self.inner.lock().records.values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<Record> {
        self.inner.lock().records.get(id).cloned()
    }

    /// Directory holding the unpacked files of an installed extension.
    pub fn package_dir(&self, id: &str) -> Option<PathBuf> {
        let inner = self.inner.lock();
        let record = inner.records.get(id)?;
        Some(self.root.join("pkg").join(id).join(&record.version))
    }

    pub fn manifest(&self, id: &str) -> Option<Manifest> {
        Manifest::load(&self.package_dir(id)?).ok()
    }

    /// Reads a packaged file; `relative` must already be a normalized path.
    pub fn read_file(&self, id: &str, relative: &str) -> Option<Vec<u8>> {
        let normalized = crate::manifest::normalize_resource(relative)?;
        let path = self.package_dir(id)?.join(normalized);
        // Symbolic links are refused at extraction, so a plain read stays inside.
        fs::read(path).ok()
    }

    pub fn data_dir(&self, id: &str) -> PathBuf {
        self.root.join("data").join(id)
    }

    /// An icon as a `data:` URL for the pages, or `None`.
    fn icon_data_url(dir: &Path, manifest: &Manifest) -> Option<String> {
        let icons = manifest.icons();
        let path = icons.best(48).map(str::to_owned).or_else(|| {
            manifest
                .action()
                .and_then(|action| action.default_icon.best(48).map(str::to_owned))
        })?;
        let bytes = fs::read(dir.join(&path)).ok()?;
        if bytes.len() > 512 * 1024 {
            return None;
        }
        let mime = match path.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
            Some("png") => "image/png",
            Some("jpg") | Some("jpeg") => "image/jpeg",
            Some("gif") => "image/gif",
            Some("webp") => "image/webp",
            Some("svg") => "image/svg+xml",
            _ => return None,
        };
        Some(format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }

    /// The icon of an installed extension as a `data:` URL.
    pub fn icon(&self, id: &str) -> Option<String> {
        let dir = self.package_dir(id)?;
        let manifest = Manifest::load(&dir).ok()?;
        Self::icon_data_url(&dir, &manifest)
    }

    /// Stages a downloaded or chosen package (CRX3, or a plain ZIP/XPI) and
    /// returns what the user is asked to approve. `expected` is the ID the
    /// package must have (Web Store installs).
    pub fn stage_bytes(
        &self,
        bytes: &[u8],
        expected: Option<&ExtensionId>,
        from_file: bool,
    ) -> Result<Review, RepoError> {
        let (zip, crx_id): (&[u8], Option<ExtensionId>) = if bytes.starts_with(b"Cr24") {
            let verified = crx::verify(bytes, expected)?;
            (verified.zip, Some(verified.id))
        } else if bytes.starts_with(b"PK") {
            if expected.is_some() {
                return Err(RepoError::Package(
                    "the store returned a package without a signature".to_owned(),
                ));
            }
            (bytes, None)
        } else {
            return Err(RepoError::Package(
                "the file is not a CRX, XPI or ZIP package".to_owned(),
            ));
        };
        let review_id = new_review_id(bytes);
        let staged = self.root.join("staging").join(&review_id);
        archive::extract(zip, &staged, &Limits::default())?;
        let id = match crx_id {
            Some(id) => id,
            None => derive_id(&staged, bytes),
        };
        self.finish_stage(review_id, staged, id, from_file)
    }

    /// Stages an unpacked extension folder (copied, so the original can change).
    pub fn stage_dir(&self, source: &Path) -> Result<Review, RepoError> {
        let review_id = new_review_id(source.to_string_lossy().as_bytes());
        let staged = self.root.join("staging").join(&review_id);
        archive::copy_dir(source, &staged, &Limits::default())?;
        let id = manifest_key_id(&staged)
            .unwrap_or_else(|| ExtensionId::from_source_path(&source.to_string_lossy()));
        self.finish_stage(review_id, staged, id, true)
    }

    fn finish_stage(
        &self,
        review_id: String,
        staged: PathBuf,
        id: ExtensionId,
        from_file: bool,
    ) -> Result<Review, RepoError> {
        let result = (|| {
            let manifest = Manifest::load(&staged)
                .map_err(|error| RepoError::Package(error.to_string()))?;
            if !matches!(manifest.manifest_version(), 2 | 3) {
                return Err(RepoError::Package(
                    "only manifest version 2 and 3 extensions can be installed".to_owned(),
                ));
            }
            let version = manifest
                .version()
                .ok_or_else(|| RepoError::Package("the manifest has no valid version".to_owned()))?
                .to_owned();
            let name = manifest
                .name()
                .filter(|name| !name.is_empty())
                .ok_or_else(|| RepoError::Package("the manifest has no name".to_owned()))?;
            let update = self.inner.lock().records.contains_key(id.as_str());
            Ok(Review {
                review_id: review_id.clone(),
                id: id.to_string(),
                name,
                version,
                description: manifest.description().unwrap_or_default(),
                warnings: permissions::warnings(&manifest),
                limitations: limits::limitations(&manifest, &manifest.permissions()),
                icon: Self::icon_data_url(&staged, &manifest),
                update,
                from_file,
            })
        })();
        match result {
            Ok(review) => {
                self.inner.lock().pending.insert(
                    review_id,
                    Pending {
                        review: review.clone(),
                        staged,
                    },
                );
                Ok(review)
            }
            Err(error) => {
                let _ = fs::remove_dir_all(&staged);
                Err(error)
            }
        }
    }

    /// Drops a staged package the user declined.
    pub fn cancel(&self, review_id: &str) {
        if let Some(pending) = self.inner.lock().pending.remove(review_id) {
            let _ = fs::remove_dir_all(pending.staged);
        }
    }

    /// Installs the package behind `review_id`. A reinstall keeps the user's
    /// enabled, pinned and access choices.
    pub fn confirm(&self, id: &str, review_id: &str) -> Result<Record, RepoError> {
        let mut inner = self.inner.lock();
        let pending = inner.pending.get(review_id).ok_or(RepoError::NoReview)?;
        if pending.review.id != id {
            return Err(RepoError::NoReview);
        }
        let pending = inner.pending.remove(review_id).ok_or(RepoError::NoReview)?;
        let manifest = Manifest::load(&pending.staged)
            .map_err(|error| RepoError::Package(error.to_string()))?;
        let version = pending.review.version.clone();
        let target = self.root.join("pkg").join(id).join(&version);
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&pending.staged, &target)?;
        // Older versions are no longer needed.
        if let Ok(entries) = fs::read_dir(self.root.join("pkg").join(id)) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy() != version {
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
        }
        let hosts = {
            let mut patterns = manifest.host_permissions();
            patterns.extend(manifest.content_scripts().into_iter().flat_map(|s| s.matches));
            patterns
        };
        let previous = inner.records.get(id).cloned();
        let record = Record {
            id: id.to_owned(),
            version,
            name: pending.review.name.clone(),
            description: pending.review.description.clone(),
            enabled: previous.as_ref().is_none_or(|p| p.enabled),
            pinned: previous.as_ref().is_some_and(|p| p.pinned),
            access: previous
                .as_ref()
                .map_or_else(|| "all".to_owned(), |p| p.access.clone()),
            sites: previous.as_ref().map(|p| p.sites.clone()).unwrap_or_default(),
            from_file: pending.review.from_file,
            sideloaded: pending.review.from_file,
            warnings: pending.review.warnings.clone(),
            limitations: pending.review.limitations.clone(),
            site_scoped: !hosts.is_empty(),
            has_options: manifest.options_page().is_some(),
            manifest_version: manifest.manifest_version(),
            held_update: None,
            error: None,
        };
        inner.records.insert(id.to_owned(), record.clone());
        self.save(&inner)?;
        Ok(record)
    }

    fn change(
        &self,
        id: &str,
        edit: impl FnOnce(&mut Record),
    ) -> Result<Record, RepoError> {
        let mut inner = self.inner.lock();
        let record = inner.records.get_mut(id).ok_or(RepoError::Unknown)?;
        edit(record);
        let record = record.clone();
        self.save(&inner)?;
        Ok(record)
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<Record, RepoError> {
        self.change(id, |record| {
            record.enabled = enabled;
            record.error = None;
        })
    }

    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<Record, RepoError> {
        self.change(id, |record| record.pinned = pinned)
    }

    /// `mode` is `all`, `click` or `sites`.
    pub fn set_access(&self, id: &str, mode: &str, sites: &[String]) -> Result<Record, RepoError> {
        if !matches!(mode, "all" | "click" | "sites") {
            return Err(RepoError::Invalid(format!("unknown access mode {mode:?}")));
        }
        let sites: Vec<String> = sites
            .iter()
            .filter(|site| crate::matching::MatchPattern::parse(site).is_some())
            .cloned()
            .collect();
        self.change(id, |record| {
            record.access = mode.to_owned();
            record.sites = sites;
        })
    }

    /// Records a held error (shown as the failed state) for an extension.
    pub fn set_error(&self, id: &str, error: Option<String>) {
        let _ = self.change(id, |record| record.error = error);
    }

    pub fn set_held_update(&self, id: &str, version: Option<String>) {
        let _ = self.change(id, |record| record.held_update = version);
    }

    /// Removes the extension, its files and its stored data.
    pub fn uninstall(&self, id: &str) -> Result<(), RepoError> {
        let mut inner = self.inner.lock();
        inner.records.remove(id).ok_or(RepoError::Unknown)?;
        self.save(&inner)?;
        let _ = fs::remove_dir_all(self.root.join("pkg").join(id));
        let _ = fs::remove_dir_all(self.root.join("data").join(id));
        Ok(())
    }

    /// The current store version of `id` when newer than the installed one.
    pub fn newer_in_store(&self, id: &str) -> Option<String> {
        let record = self.get(id)?;
        if record.from_file {
            return None;
        }
        let parsed = ExtensionId::parse(id)?;
        let info = crate::download::latest_version(&parsed)?;
        let version = info.version?;
        (info.status == "ok"
            && store::compare_versions(&version, &record.version) == std::cmp::Ordering::Greater)
            .then_some(version)
    }
}

fn new_review_id(seed: &[u8]) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut hash = Sha256::new();
    hash.update(seed.get(..seed.len().min(4096)).unwrap_or(seed));
    hash.update(nanos.to_le_bytes());
    hash.update(std::process::id().to_le_bytes());
    let digest = hash.finalize();
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// The ID a manifest `key` gives, as Chrome does.
fn manifest_key_id(dir: &Path) -> Option<ExtensionId> {
    let manifest = Manifest::load(dir).ok()?;
    let key = manifest.raw()["key"].as_str()?;
    let cleaned: String = key.chars().filter(|c| !c.is_whitespace()).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(cleaned).ok()?;
    Some(ExtensionId::from_public_key(&der))
}

/// An ID for an unsigned package: the manifest key, else the Firefox add-on
/// ID, else the package digest (so the same file always maps to one ID).
fn derive_id(dir: &Path, bytes: &[u8]) -> ExtensionId {
    if let Some(id) = manifest_key_id(dir) {
        return id;
    }
    if let Ok(manifest) = Manifest::load(dir) {
        let gecko = manifest.raw()["browser_specific_settings"]["gecko"]["id"]
            .as_str()
            .or_else(|| manifest.raw()["applications"]["gecko"]["id"].as_str());
        if let Some(gecko) = gecko {
            return ExtensionId::from_source_path(&format!("gecko:{gecko}"));
        }
    }
    ExtensionId::from_source_path(&format!("sha256:{:x}", Sha256::digest(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with_manifest(manifest: &str) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(io::Cursor::new(&mut out));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("manifest.json", options).unwrap();
            writer.write_all(manifest.as_bytes()).unwrap();
            writer.finish().unwrap();
        }
        out
    }

    #[test]
    fn installs_a_plain_zip_and_keeps_choices() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repo::open(dir.path()).unwrap();
        let zip = zip_with_manifest(
            r#"{"manifest_version":3,"name":"T","version":"1.0","host_permissions":["https://*/*"]}"#,
        );
        let review = repo.stage_bytes(&zip, None, true).unwrap();
        let record = repo.confirm(&review.id, &review.review_id).unwrap();
        assert!(record.enabled && record.site_scoped);
        repo.set_pinned(&record.id, true).unwrap();
        let again = repo.stage_bytes(&zip, None, true).unwrap();
        assert!(again.update);
        let record = repo.confirm(&again.id, &again.review_id).unwrap();
        assert!(record.pinned);
        repo.uninstall(&record.id).unwrap();
        assert!(repo.list().is_empty());
    }
}
