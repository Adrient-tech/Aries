//! V8 startup snapshots of per-isolate bootstrap state.
//!
//! What goes in a snapshot is only state that is the same for every isolate:
//! interface `FunctionTemplate`s, the Window (or worker) global templates and
//! one fresh context created from that global template. Nothing per page is
//! captured: host pointers, owner handles, realm registries, security tokens
//! and bridge objects are installed by the normal bootstrap after the context
//! is created (from the snapshot or not), exactly as before.
//!
//! The snapshot is built in a helper process ([`run_snapshot_helper`]) in two
//! passes. Pass 1 builds the state in a normal isolate while
//! `v8::external_reference_recorder` notes every native callback address V8
//! is given; that list becomes the external reference table. Pass 2 builds the
//! same state in a snapshot-creator isolate with that table and writes the
//! blob. If pass 1 saw a `v8::External` (a raw pointer that would not exist
//! in another process), or pass 2 used an address pass 1 did not see, the
//! helper refuses to write a snapshot.
//!
//! Loading ([`create_isolate`]): when a valid snapshot file exists, the isolate
//! is created from it with the rebuilt table and the manifest is kept in an
//! isolate slot. The bootstrap code then takes templates out of the snapshot
//! (`take_*`) instead of building them, and [`new_context`] creates contexts
//! from the snapshot when the requested global template is the snapshotted
//! one. Any mismatch falls back to the normal path.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use std::pin::pin;

use anyhow::{Context as _, Result, anyhow, bail};
use aries_v8_init::startup_snapshot::{self as files, SnapshotManifest};

pub(crate) use aries_v8_init::startup_snapshot::{
    KIND_PAGE, KIND_WORKER_DEDICATED, KIND_WORKER_SERVICE, KIND_WORKER_SHARED,
};

/// What a builder wants in the snapshot.
#[derive(Default)]
pub(crate) struct SnapshotContents<'s> {
    /// Isolate data by role name.
    pub(crate) data: Vec<(String, v8::Local<'s, v8::Data>)>,
    /// Contexts to add, by role name, with the global template to create them from.
    pub(crate) contexts: Vec<(String, v8::Local<'s, v8::ObjectTemplate>)>,
}

/// Isolate slot: the manifest of the snapshot this isolate was created from.
struct IsolateSnapshot {
    kind: &'static str,
    manifest: SnapshotManifest,
}

/// Isolate slot: snapshot contexts by the global template they came from.
#[derive(Default)]
struct SnapshotContexts(Vec<(v8::Global<v8::ObjectTemplate>, usize)>);

/// Create an isolate of `kind`, from the startup snapshot when one is ready.
/// `configure` adds the caller's own settings to the parameters.
pub(crate) fn create_isolate(
    kind: &str,
    configure: impl FnOnce(v8::CreateParams) -> v8::CreateParams,
) -> v8::OwnedIsolate {
    let (params, snapshot) = files::create_params(kind);
    let mut isolate = v8::Isolate::new(configure(params));
    // Page isolates drain queued background and live-stream compiles on this
    // thread (`prepare_queued`), so script fetches issued here may stream.
    if kind == KIND_PAGE {
        aries_v8_init::background_compile::register_isolate_thread();
    }
    if let Some(snapshot) = snapshot {
        match SnapshotManifest::parse(snapshot.manifest) {
            Some(manifest) if manifest.kind == snapshot.kind => {
                isolate.set_slot(IsolateSnapshot {
                    kind: snapshot.kind,
                    manifest,
                });
            }
            _ => {
                tracing::warn!(kind, "V8 startup snapshot manifest is invalid; discarding it");
                files::discard(kind);
            }
        }
    }
    isolate
}

/// Whether this isolate came from a snapshot of `kind`.
pub(crate) fn isolate_has_snapshot(isolate: &v8::Isolate, kind: &str) -> bool {
    isolate
        .get_slot::<IsolateSnapshot>()
        .is_some_and(|snapshot| snapshot.kind == kind)
}

/// Snapshot roles with the given prefix, sorted.
pub(crate) fn snapshot_roles(isolate: &v8::Isolate, prefix: &str) -> Vec<String> {
    let Some(snapshot) = isolate.get_slot::<IsolateSnapshot>() else {
        return Vec::new();
    };
    let mut roles: Vec<String> = snapshot
        .manifest
        .data
        .keys()
        .filter(|role| role.starts_with(prefix))
        .cloned()
        .collect();
    roles.sort();
    roles
}

fn data_index(isolate: &v8::Isolate, role: &str) -> Option<usize> {
    isolate
        .get_slot::<IsolateSnapshot>()?
        .manifest
        .data
        .get(role)
        .copied()
}

/// Take a `FunctionTemplate` out of the snapshot (once per role).
pub(crate) fn take_function_template<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    role: &str,
) -> Option<v8::Local<'s, v8::FunctionTemplate>> {
    let index = data_index(scope, role)?;
    scope
        .isolate_data_from_snapshot_once::<v8::FunctionTemplate>(index)
        .ok()
}

/// Take an `ObjectTemplate` out of the snapshot (once per role).
pub(crate) fn take_object_template<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    role: &str,
) -> Option<v8::Local<'s, v8::ObjectTemplate>> {
    let index = data_index(scope, role)?;
    scope
        .isolate_data_from_snapshot_once::<v8::ObjectTemplate>(index)
        .ok()
}

/// Remember that contexts made from `template` may come from snapshot
/// context `role`.
pub(crate) fn register_snapshot_context(
    scope: &mut v8::PinScope<'_, '_, ()>,
    role: &str,
    template: v8::Local<'_, v8::ObjectTemplate>,
) {
    let Some(index) = scope
        .get_slot::<IsolateSnapshot>()
        .and_then(|snapshot| snapshot.manifest.contexts.get(role).copied())
    else {
        return;
    };
    let global = v8::Global::new(scope, template);
    if scope.get_slot::<SnapshotContexts>().is_none() {
        scope.set_slot(SnapshotContexts::default());
    }
    if let Some(contexts) = scope.get_slot_mut::<SnapshotContexts>() {
        contexts.0.push((global, index));
    }
}

/// The snapshot became unusable for this isolate (restore failed half way).
/// Contexts are created the normal way from now on, and the file is rebuilt.
pub(crate) fn abandon_snapshot(scope: &mut v8::PinScope<'_, '_, ()>) {
    if let Some(snapshot) = scope.remove_slot::<IsolateSnapshot>() {
        files::discard(snapshot.kind);
    }
    drop(scope.remove_slot::<SnapshotContexts>());
}

/// `v8::Context::new`, but taken from the startup snapshot when the global
/// template is the snapshotted one. The result is the same fresh context
/// either way; bootstrap code runs on it afterwards as usual.
pub(crate) fn new_context<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    options: v8::ContextOptions<'s>,
) -> v8::Local<'s, v8::Context> {
    let v8::ContextOptions {
        global_template,
        global_object,
        microtask_queue,
    } = options;
    if let Some(template) = global_template {
        let index = scope.get_slot::<SnapshotContexts>().and_then(|contexts| {
            contexts
                .0
                .iter()
                .find(|(global, _)| v8::Local::new(scope, global) == template)
                .map(|(_, index)| *index)
        });
        if let Some(index) = index
            && let Some(context) = v8::Context::from_snapshot(
                scope,
                index,
                v8::ContextOptions {
                    global_template: None,
                    global_object,
                    microtask_queue,
                },
            )
        {
            return context;
        }
    }
    v8::Context::new(
        scope,
        v8::ContextOptions {
            global_template,
            global_object,
            microtask_queue,
        },
    )
}

// ---------------------------------------------------------------------------
// Helper process
// ---------------------------------------------------------------------------

fn build_contents<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    kind: &str,
) -> Result<SnapshotContents<'s>> {
    match kind {
        KIND_PAGE => crate::context_bootstrap::page_snapshot_contents(scope),
        KIND_WORKER_DEDICATED | KIND_WORKER_SHARED | KIND_WORKER_SERVICE => {
            crate::worker::worker_snapshot_contents(scope, kind)
        }
        other => bail!("unknown V8 snapshot kind `{other}`"),
    }
}

/// Trial load in the throw-away verification process: create an isolate from
/// the file and a context from every context entry of its manifest. If V8
/// aborts on a bad blob, only this process dies and the file is deleted.
fn verify_snapshot_file(kind: &str, file: &Path) -> Result<()> {
    let snapshot = files::load_for_verify(kind, file)
        .ok_or_else(|| anyhow!("snapshot file failed validation"))?;
    let manifest = SnapshotManifest::parse(snapshot.manifest)
        .filter(|manifest| manifest.kind == snapshot.kind)
        .ok_or_else(|| anyhow!("snapshot manifest is invalid"))?;
    let params = v8::CreateParams::default()
        .allow_atomics_wait(false)
        .snapshot_blob(v8::StartupData::from(snapshot.blob))
        .external_references(Cow::Borrowed(snapshot.external_references));
    let mut isolate = v8::Isolate::new(params);
    let scope = pin!(v8::HandleScope::new(&mut isolate));
    let scope = &mut scope.init();
    for index in manifest.contexts.values() {
        if v8::Context::from_snapshot(scope, *index, Default::default()).is_none() {
            bail!("snapshot context {index} cannot be restored");
        }
    }
    Ok(())
}

/// Entry point of `aries --aries-helper=v8-snapshot <kind> <output>`. Builds
/// the snapshot for `kind` and writes it to `out`. Any error (or a V8 abort)
/// leaves no file, and the browser keeps working without a snapshot.
pub fn run_snapshot_helper(kind: &str, out: &Path) -> Result<()> {
    aries_v8_init::ensure_v8_initialized_with_flags(
        Some(crate::v8_platform::initialization_flags()),
        crate::v8_platform::create_platform,
    );
    if std::env::var_os("ARIES_V8_SNAPSHOT_VERIFY").is_some() {
        return verify_snapshot_file(kind, out);
    }

    // Pass 1: build in a normal isolate and record every native address.
    v8::external_reference_recorder::start();
    let pass_one = (|| -> Result<()> {
        let mut isolate = v8::Isolate::new(v8::CreateParams::default().allow_atomics_wait(false));
        let scope = pin!(v8::HandleScope::new(&mut isolate));
        let scope = &mut scope.init();
        let contents = build_contents(scope, kind)?;
        for (_, template) in &contents.contexts {
            let _ = v8::Context::new(
                scope,
                v8::ContextOptions {
                    global_template: Some(*template),
                    ..Default::default()
                },
            );
        }
        let _ = v8::Context::new(scope, Default::default());
        Ok(())
    })();
    let recorded = v8::external_reference_recorder::finish();
    pass_one.context("snapshot pass 1 failed")?;
    if !recorded.externals.is_empty() {
        bail!(
            "snapshot state holds {} raw pointer(s) (v8::External); refusing to snapshot",
            recorded.externals.len()
        );
    }
    let allowed: HashSet<usize> = recorded.functions.iter().copied().collect();
    let mut table: Vec<v8::ExternalReference> = recorded
        .functions
        .iter()
        .map(|address| v8::ExternalReference {
            pointer: *address as *mut std::ffi::c_void,
        })
        .collect();
    table.push(v8::ExternalReference {
        pointer: std::ptr::null_mut(),
    });
    let table: &'static [v8::ExternalReference] = Box::leak(table.into_boxed_slice());

    // Pass 2: the same state in a snapshot creator.
    v8::external_reference_recorder::start();
    let mut creator = v8::Isolate::snapshot_creator(
        Some(Cow::Borrowed(table)),
        Some(v8::CreateParams::default().allow_atomics_wait(false)),
    );
    let mut manifest = SnapshotManifest {
        kind: kind.to_owned(),
        ..Default::default()
    };
    let pass_two = (|| -> Result<()> {
        let scope = pin!(v8::HandleScope::new(&mut creator));
        let scope = &mut scope.init();
        let contents = build_contents(scope, kind)?;
        for (role, data) in contents.data {
            let index = scope.add_isolate_data(data);
            manifest.data.insert(role, index);
        }
        for (role, template) in contents.contexts {
            let context = v8::Context::new(
                scope,
                v8::ContextOptions {
                    global_template: Some(template),
                    ..Default::default()
                },
            );
            let index = scope.add_context(context);
            manifest.contexts.insert(role, index);
        }
        let default_context = v8::Context::new(scope, Default::default());
        scope.set_default_context(default_context);
        Ok(())
    })();
    let second = v8::external_reference_recorder::finish();
    pass_two.context("snapshot pass 2 failed")?;
    if !second.externals.is_empty() {
        bail!("snapshot pass 2 created raw pointers; refusing to snapshot");
    }
    if let Some(address) = second.functions.iter().find(|address| !allowed.contains(address)) {
        bail!("snapshot pass 2 used native address {address:#x} that pass 1 did not; refusing");
    }
    let blob = creator
        .create_blob(v8::FunctionCodeHandling::Keep)
        .ok_or_else(|| anyhow!("V8 did not produce a snapshot blob"))?;
    files::write_file(out, kind, &blob, &manifest.render(), &recorded.functions)
        .context("could not write the snapshot file")?;
    Ok(())
}
