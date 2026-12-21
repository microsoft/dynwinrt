// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Classic-COM metadata projection and target-language generation.

pub mod capability;
mod completion;
mod ir;
mod javascript;
mod model;
mod project;
mod python;
mod typedef_inventory;
pub mod unsafe_ir;

use crate::com_metadata::{ComCoclassMeta, ComInterfaceMeta};

pub use completion::{
    generate_audio_completion_files, generate_audio_completion_files_with_session,
    generate_py_audio_completion_files, generate_py_audio_completion_files_with_session,
    validate_audio_completion,
};
pub use javascript::layout::{canonical_module_file_path, canonical_module_path};
pub use javascript::render::{ComGeneratedOutput, com_public_import_name, com_runtime_import_name};
pub use javascript::runtime::com_support_import;
pub const COM_SUPPORT_SUBPATH: &str = "com-support/v1";
pub use python::{PyComGeneratedOutput, canonical_py_module_file_path, canonical_py_module_path};
pub use unsafe_ir::{
    PY_UNSAFE_RUNTIME_PUBLIC_EXPORTS, PyUnsafeGeneratedOutput, Stage2Coverage,
    UNSAFE_SUPPORT_SCHEMA_VERSION, UnsafeGeneratedOutput, UnsafeInterfaceSupport,
    generate_py_unsafe_interface_files, generate_py_unsafe_interface_files_with_metadata,
    generate_unsafe_interface_files, generate_unsafe_interface_files_with_metadata,
    measure_stage2_coverage, plan_unsafe_interface, plan_unsafe_interface_with_metadata,
    py_unsafe_module_path, render_py_unsafe_interface_plan, render_py_unsafe_runtime_files,
    render_unsafe_package_files, validate_py_unsafe_supports, validate_unsafe_supports,
    windows_relative_path_key,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafeCleanupAvailability {
    NoneRequired,
    StandardSupported,
}

pub(in crate::codegen::com) fn safe_cleanup_availability_of(
    projected: &ir::ProjectedComInterface,
) -> SafeCleanupAvailability {
    let owns_native_result = projected
        .methods
        .iter()
        .flat_map(|method| &method.results)
        .any(|result| {
            !matches!(
                result.conversion,
                ir::ResultConversion::Value
                    | ir::ResultConversion::BorrowedHandle
                    | ir::ResultConversion::Buffer
                    | ir::ResultConversion::PlainArray
            )
        });
    if owns_native_result {
        SafeCleanupAvailability::StandardSupported
    } else {
        SafeCleanupAvailability::NoneRequired
    }
}

pub fn safe_interface_cleanup_availability(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
) -> Result<SafeCleanupAvailability, String> {
    let projected = project::project_com_interface(meta, winmd_paths)?;
    Ok(safe_cleanup_availability_of(&projected))
}

pub fn generate_com_interface_files(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
) -> Result<ComGeneratedOutput, String> {
    javascript::generate_com_interface_files_with_optional_session(meta, winmd_paths, None)
}

pub fn generate_com_interface_files_with_session(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<ComGeneratedOutput, String> {
    javascript::generate_com_interface_files_with_session(meta, winmd_paths, session)
}

/// Bounded copy facades must never be counted as complete native interfaces.
pub fn generate_complete_com_interface_files(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
) -> Result<ComGeneratedOutput, String> {
    let output = generate_com_interface_files(meta, winmd_paths)?;
    if crate::com_metadata::borrowed::is_copy_only(meta) {
        return Err(
            "Bounded owned-copy projection only; full native interface remains unsupported".into(),
        );
    }
    Ok(output)
}

pub fn generate_complete_com_interface_files_with_session(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<ComGeneratedOutput, String> {
    let output = generate_com_interface_files_with_session(meta, winmd_paths, session)?;
    if crate::com_metadata::borrowed::is_copy_only(meta) {
        return Err(
            "Bounded owned-copy projection only; full native interface remains unsupported".into(),
        );
    }
    Ok(output)
}

pub(in crate::codegen::com) struct SafeInterfaceEvaluation {
    pub evidence_dependencies: crate::contract_registry::EvidenceDependencies,
    pub cleanup: SafeCleanupAvailability,
}

pub(in crate::codegen::com) fn evaluate_complete_js_interface(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<SafeInterfaceEvaluation, String> {
    let projected = project::project_com_interface_with_session(meta, winmd_paths, Some(session))?;
    let _output =
        javascript::render_projected_interface_closure(&projected, winmd_paths, Some(session))?;
    if crate::com_metadata::borrowed::is_copy_only(meta) {
        return Err(
            "Bounded owned-copy projection only; full native interface remains unsupported".into(),
        );
    }
    Ok(SafeInterfaceEvaluation {
        cleanup: safe_cleanup_availability_of(&projected),
        evidence_dependencies: projected.evidence_dependencies,
    })
}

pub(in crate::codegen::com) fn evaluate_complete_py_interface(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<SafeInterfaceEvaluation, String> {
    let (projected, flag_enums) =
        project::project_com_interface_with_flags_and_session(meta, winmd_paths, Some(session))?;
    let _output = python::render_projected_py_interface_closure(
        &projected,
        &flag_enums,
        winmd_paths,
        Some(session),
    )?;
    if crate::com_metadata::borrowed::is_copy_only(meta) {
        return Err(
            "Bounded owned-copy projection only; full native interface remains unsupported".into(),
        );
    }
    Ok(SafeInterfaceEvaluation {
        cleanup: safe_cleanup_availability_of(&projected),
        evidence_dependencies: projected.evidence_dependencies,
    })
}

pub(in crate::codegen::com) fn enumerator_interface_refs(
    projected: &ir::ProjectedComInterface,
) -> std::collections::BTreeSet<(String, String)> {
    let mut refs = std::collections::BTreeSet::new();
    for method in &projected.methods {
        if let ir::ProjectedComMethodKind::EnumeratorNext {
            interface: Some(interface),
            ..
        } = &method.kind
        {
            refs.insert((interface.namespace.clone(), interface.name.clone()));
        }
        for typ in method
            .params
            .iter()
            .map(|param| &param.typ)
            .chain(method.results.iter().map(|result| &result.typ))
        {
            if let ir::ComType::OwningArray {
                interface: Some(interface),
                ..
            } = typ
            {
                refs.insert((interface.namespace.clone(), interface.name.clone()));
            }
        }
    }
    refs
}

pub fn generate_com_coclass_files(
    meta: &ComCoclassMeta,
    winmd_paths: &str,
) -> Result<ComGeneratedOutput, String> {
    javascript::generate_com_coclass_files_with_optional_session(meta, winmd_paths, None)
}

pub fn generate_com_coclass_files_with_session(
    meta: &ComCoclassMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<ComGeneratedOutput, String> {
    javascript::generate_com_coclass_files_with_session(meta, winmd_paths, session)
}

pub fn generate_py_com_interface_files(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
) -> Result<PyComGeneratedOutput, String> {
    python::generate_py_com_interface_files_with_optional_session(meta, winmd_paths, None)
}

pub fn generate_py_com_interface_files_with_session(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<PyComGeneratedOutput, String> {
    python::generate_py_com_interface_files_with_session(meta, winmd_paths, session)
}

/// Bounded copy facades must never be counted as complete native interfaces.
pub fn generate_complete_py_com_interface_files(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
) -> Result<PyComGeneratedOutput, String> {
    let output = generate_py_com_interface_files(meta, winmd_paths)?;
    if crate::com_metadata::borrowed::is_copy_only(meta) {
        return Err(
            "Bounded owned-copy projection only; full native interface remains unsupported".into(),
        );
    }
    Ok(output)
}

pub fn generate_complete_py_com_interface_files_with_session(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<PyComGeneratedOutput, String> {
    let output = generate_py_com_interface_files_with_session(meta, winmd_paths, session)?;
    if crate::com_metadata::borrowed::is_copy_only(meta) {
        return Err(
            "Bounded owned-copy projection only; full native interface remains unsupported".into(),
        );
    }
    Ok(output)
}

pub fn generate_py_com_coclass_files(
    meta: &ComCoclassMeta,
    winmd_paths: &str,
) -> Result<PyComGeneratedOutput, String> {
    python::generate_py_com_coclass_files_with_optional_session(meta, winmd_paths, None)
}

pub fn generate_py_com_coclass_files_with_session(
    meta: &ComCoclassMeta,
    winmd_paths: &str,
    session: &crate::com_metadata::ComMetadataSession,
) -> Result<PyComGeneratedOutput, String> {
    python::generate_py_com_coclass_files_with_session(meta, winmd_paths, session)
}
