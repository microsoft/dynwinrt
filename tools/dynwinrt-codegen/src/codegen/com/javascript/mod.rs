// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub(super) mod layout;
pub(super) mod naming;
pub(super) mod overloads;
pub(super) mod render;
pub(super) mod runtime;
mod types;

use std::collections::{BTreeMap, BTreeSet};

use crate::com_metadata::{ComCoclassMeta, ComInterfaceMeta};

use super::ir::ProjectedComInterface;
use super::project;

pub(super) fn generate_com_interface_files_with_session(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: Option<&crate::com_metadata::ComMetadataSession>,
) -> Result<render::ComGeneratedOutput, String> {
    let owned_session = if session.is_none() && !winmd_paths.is_empty() {
        crate::com_metadata::ComMetadataSession::open(winmd_paths)
    } else {
        None
    };
    let effective_session = session.or(owned_session.as_ref());
    let projected =
        project::project_com_interface_with_session(meta, winmd_paths, effective_session)?;
    render_projected_interface_closure(&projected, winmd_paths, effective_session)
}

pub(super) fn render_projected_interface_closure(
    projected: &ProjectedComInterface,
    winmd_paths: &str,
    session: Option<&crate::com_metadata::ComMetadataSession>,
) -> Result<render::ComGeneratedOutput, String> {
    let js_projected = overloads::finalize_js_interface(projected)?;
    let mut output = render::render_com_interface(&js_projected)?;
    let mut pending = super::enumerator_interface_refs(projected);
    let mut generated = BTreeSet::from([(projected.namespace.clone(), projected.name.clone())]);
    let mut extras = output.extra_files.drain(..).collect::<BTreeMap<_, _>>();
    while let Some((namespace, name)) = pending.pop_first() {
        if !generated.insert((namespace.clone(), name.clone())) {
            continue;
        }

        let referenced = if let Some(session) = session {
            crate::com_metadata::parse_com_interface_with_com_session(session, &namespace, &name)
        } else {
            crate::com_metadata::parse_com_interface(winmd_paths, &namespace, &name)
        }
        .ok_or_else(|| {
            format!("owning array element interface {namespace}.{name} could not be resolved")
        })?;
        let referenced_projected =
            project::project_com_interface_with_session(&referenced, winmd_paths, session)
                .or_else(|_| project::project_com_reference_interface(&referenced))?;
        pending.extend(super::enumerator_interface_refs(&referenced_projected));
        let js_referenced = overloads::finalize_js_interface(&referenced_projected)?;
        let rendered = render::render_com_interface(&js_referenced)?;
        insert_extra(
            &mut extras,
            layout::canonical_module_file_path(&namespace, &name, "js")?,
            rendered.js,
        )?;
        insert_extra(
            &mut extras,
            layout::canonical_module_file_path(&namespace, &name, "d.ts")?,
            rendered.dts,
        )?;
        for (file, content) in rendered.extra_files {
            insert_extra(&mut extras, file, content)?;
        }
    }
    output.extra_files = extras.into_iter().collect();
    Ok(output)
}

pub(super) fn generate_com_coclass_files_with_session(
    meta: &ComCoclassMeta,
    winmd_paths: &str,
    session: Option<&crate::com_metadata::ComMetadataSession>,
) -> Result<render::ComGeneratedOutput, String> {
    let owned_session = if session.is_none() && !winmd_paths.is_empty() {
        crate::com_metadata::ComMetadataSession::open(winmd_paths)
    } else {
        None
    };
    let effective_session = session.or(owned_session.as_ref());
    let projected =
        project::project_com_coclass_with_session(meta, winmd_paths, effective_session)?;
    let js_projected = overloads::finalize_js_coclass(&projected)?;
    render::render_com_coclass(&js_projected)
}

fn insert_extra(
    extras: &mut BTreeMap<String, String>,
    file: String,
    content: String,
) -> Result<(), String> {
    if let Some(existing) = extras.insert(file.clone(), content.clone())
        && existing != content
    {
        return Err(format!(
            "EnumeratorNext referenced interface generation produced conflicting `{file}`"
        ));
    }
    Ok(())
}
