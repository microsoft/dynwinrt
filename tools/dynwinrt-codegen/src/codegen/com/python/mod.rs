// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python Safe Classic COM code generation consuming only the validated,
//! language-neutral COM IR (`codegen/com/ir.rs`, `codegen/com/project/`).

pub(super) mod layout;
pub(super) mod naming;
pub(super) mod overloads;
pub(super) mod render;
pub(super) mod runtime;
pub(super) mod stubs;
pub(super) mod types;

use std::collections::{BTreeMap, BTreeSet};

use crate::com_metadata::{ComCoclassMeta, ComInterfaceMeta};

use super::ir::ProjectedComInterface;
use super::project;

pub use layout::{canonical_py_module_file_path, canonical_py_module_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyComGeneratedOutput {
    pub py: String,
    pub pyi: String,
    pub extra_files: Vec<(String, String)>,
}

pub(super) fn generate_py_com_interface_files_with_session(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<PyComGeneratedOutput, String> {
    generate_py_com_interface_files_with_optional_session(meta, winmd_paths, Some(session))
}

pub(super) fn generate_py_com_interface_files_with_optional_session(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: Option<&crate::com_metadata::ComMetadataSession>,
) -> Result<PyComGeneratedOutput, String> {
    let owned_session = if session.is_none() && !winmd_paths.is_empty() {
        crate::com_metadata::ComMetadataSession::try_open(winmd_paths)?
    } else {
        None
    };
    let effective_session = session.or(owned_session.as_ref());
    let (projected, flag_enums) = project::project_com_interface_with_flags_and_session(
        meta,
        winmd_paths,
        effective_session,
    )?;
    render_projected_py_interface_closure(&projected, &flag_enums, winmd_paths, effective_session)
}

pub(super) fn render_projected_py_interface_closure(
    projected: &ProjectedComInterface,
    flag_enums: &BTreeSet<(String, String)>,
    winmd_paths: &str,
    session: Option<&crate::com_metadata::ComMetadataSession>,
) -> Result<PyComGeneratedOutput, String> {
    let py_projected = overloads::finalize_py_interface(projected, flag_enums)?;
    let mut output = render::render_py_com_interface(&py_projected)?;
    let mut pending = super::enumerator_interface_refs(projected);
    let mut generated = BTreeSet::from([(projected.namespace.clone(), projected.name.clone())]);
    let mut extras = output.extra_files.drain(..).collect::<BTreeMap<_, _>>();
    while let Some((namespace, name)) = pending.pop_first() {
        if !generated.insert((namespace.clone(), name.clone())) {
            continue;
        }
        let session = session.ok_or_else(|| {
            format!(
                "owning array element interface {namespace}.{name} requires an open ComMetadataSession"
            )
        })?;
        let referenced =
            crate::com_metadata::parse_com_interface_with_com_session(session, &namespace, &name)?
                .ok_or_else(|| {
                    format!(
                        "owning array element interface {namespace}.{name} could not be resolved"
                    )
                })?;
        let (referenced_projected, referenced_flags) =
            project::project_com_interface_with_flags_and_session(
                &referenced,
                winmd_paths,
                Some(session),
            )
            .or_else(|_| {
                project::project_com_reference_interface(&referenced)
                    .map(|proj| (proj, BTreeSet::new()))
            })?;
        pending.extend(super::enumerator_interface_refs(&referenced_projected));
        let py_referenced =
            overloads::finalize_py_interface(&referenced_projected, &referenced_flags)?;
        let rendered = render::render_py_com_interface(&py_referenced)?;
        insert_extra(
            &mut extras,
            layout::canonical_py_module_file_path(&namespace, &name, "py")?,
            rendered.py,
        )?;
        insert_extra(
            &mut extras,
            layout::canonical_py_module_file_path(&namespace, &name, "pyi")?,
            rendered.pyi,
        )?;
        for (file, content) in rendered.extra_files {
            insert_extra(&mut extras, file, content)?;
        }
    }
    output.extra_files = extras.into_iter().collect();
    Ok(output)
}

pub(super) fn generate_py_com_coclass_files_with_session(
    meta: &ComCoclassMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<PyComGeneratedOutput, String> {
    generate_py_com_coclass_files_with_optional_session(meta, winmd_paths, Some(session))
}

pub(super) fn generate_py_com_coclass_files_with_optional_session(
    meta: &ComCoclassMeta,
    winmd_paths: &str,
    session: Option<&crate::com_metadata::ComMetadataSession>,
) -> Result<PyComGeneratedOutput, String> {
    let owned_session = if session.is_none() && !winmd_paths.is_empty() {
        crate::com_metadata::ComMetadataSession::try_open(winmd_paths)?
    } else {
        None
    };
    let effective_session = session.or(owned_session.as_ref());
    let (projected, flag_enums) =
        project::project_com_coclass_with_flags_and_session(meta, winmd_paths, effective_session)?;
    let py_projected = overloads::finalize_py_coclass(&projected, &flag_enums)?;
    render::render_py_com_coclass(&py_projected)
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
