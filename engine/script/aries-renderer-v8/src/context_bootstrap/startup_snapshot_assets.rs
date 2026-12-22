//! What the context bootstrap puts into, and takes out of, a V8 startup
//! snapshot (see `crate::startup_snapshot`).

use std::rc::Rc;

use anyhow::{Result, anyhow};

use super::exposed_interfaces::{ExposedInterfaceTemplateRegistry, RealmKind, TemplateBuildProfile};
use super::specs::constructor_specs;
use crate::startup_snapshot::{
    SnapshotContents, snapshot_roles, take_function_template,
};

const INTERFACE_ROLE_PREFIX: &str = "iface/";

fn interface_role(index: usize, name: &str) -> String {
    format!("{INTERFACE_ROLE_PREFIX}{index}/{name}")
}

fn parse_interface_role(role: &str) -> Option<(usize, &str)> {
    let rest = role.strip_prefix(INTERFACE_ROLE_PREFIX)?;
    let (index, name) = rest.split_once('/')?;
    Some((index.parse().ok()?, name))
}

/// Add every interface template the registry built so far.
pub(crate) fn push_registry_templates<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
    contents: &mut SnapshotContents<'s>,
) {
    let Some(registry) = ExposedInterfaceTemplateRegistry::current(scope) else {
        return;
    };
    for (index, name, template) in registry.ready_templates_for_snapshot(scope) {
        contents
            .data
            .push((interface_role(index, name), template.into()));
    }
}

/// Install the interface registry for `realm` and put back the templates the
/// snapshot holds, so later lazy builds inherit from the same objects.
pub(in crate::context_bootstrap) fn restore_registry_from_snapshot(
    scope: &mut v8::PinScope<'_, '_, ()>,
    realm: RealmKind,
) -> Result<Rc<ExposedInterfaceTemplateRegistry>> {
    let profile = TemplateBuildProfile::for_realm(realm);
    let registry = match ExposedInterfaceTemplateRegistry::current(scope) {
        Some(registry) if registry.profile() == profile => registry,
        Some(_) => return Err(anyhow!("interface registry already installed for another realm")),
        None => ExposedInterfaceTemplateRegistry::install(scope, constructor_specs(), profile)?,
    };
    for role in snapshot_roles(scope, INTERFACE_ROLE_PREFIX) {
        let (index, name) = parse_interface_role(&role)
            .ok_or_else(|| anyhow!("bad snapshot interface role `{role}`"))?;
        let template = take_function_template(scope, &role)
            .ok_or_else(|| anyhow!("snapshot has no template for `{role}`"))?;
        registry.restore_template_from_snapshot(scope, index, name, template)?;
    }
    Ok(registry)
}

/// Drop the isolate's interface registry after a failed snapshot restore, so
/// the normal build starts from a clean registry.
pub(crate) fn reset_interface_registry(scope: &mut v8::PinScope<'_, '_, ()>) {
    drop(scope.remove_slot::<Rc<ExposedInterfaceTemplateRegistry>>());
}

/// Worker isolates: restore the worker realm's interface registry.
pub(crate) fn restore_worker_registry_from_snapshot(
    scope: &mut v8::PinScope<'_, '_, ()>,
    realm: RealmKind,
) -> Result<()> {
    restore_registry_from_snapshot(scope, realm).map(|_| ())
}

/// Snapshot contents for a Window isolate: interface templates, the
/// same-origin and cross-origin Window global templates and one fresh Window
/// context.
pub(crate) fn page_snapshot_contents<'s>(
    scope: &mut v8::PinScope<'s, '_, ()>,
) -> Result<SnapshotContents<'s>> {
    let assets = super::ContextBootstrapAssets::build(scope)?;
    let global = assets.global_template(scope);
    let cross = assets.cross_origin_window_global_template(scope);
    let mut contents = SnapshotContents::default();
    contents.data.push(("global".to_owned(), global.into()));
    contents.data.push(("cross".to_owned(), cross.into()));
    push_registry_templates(scope, &mut contents);
    contents.contexts.push(("window".to_owned(), global));
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_roles_round_trip() {
        let role = interface_role(12, "EventTarget");
        assert_eq!(parse_interface_role(&role), Some((12, "EventTarget")));
        assert_eq!(parse_interface_role("global"), None);
    }
}
