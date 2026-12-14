// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use super::super::{
    ir::{
        CopyArguments, CopyResult, ProjectedBorrowedCopy, ProjectedBorrowedOperation,
        ProjectedBorrowedStorage,
    },
    model::borrowed::ValidatedStorage,
};
use dynwinrt_com_contracts::{InputKind, ResultMapping};

pub(super) fn project(storage: ValidatedStorage) -> Result<ProjectedBorrowedStorage, String> {
    let copy_only = storage.copy.as_ref().is_some_and(|copy| copy.copy_only);
    let context_effects = storage
        .effects
        .into_iter()
        .map(|(slot, evidence)| {
            Ok((
                slot,
                serde_json::to_string(&serde_json::json!({
                    "version": 1,
                    "effect": evidence.effect.as_deref(),
                    "metadata_sha256": crate::com_metadata::borrowed::METADATA_SHA256,
                    "fingerprint": evidence.fingerprint,
                }))
                .map_err(|error| error.to_string())?,
            ))
        })
        .collect::<Result<_, String>>()?;
    let copy = storage
        .copy
        .map(|plan| {
            let operations = plan
                .operations
                .iter()
                .map(|op| ProjectedBorrowedOperation {
                    op: op.api,
                    arguments: match op.arguments {
                        InputKind::None => CopyArguments::None,
                        InputKind::Bytes => CopyArguments::Bytes,
                        InputKind::Frames => CopyArguments::Frames,
                        InputKind::Rectangle => CopyArguments::Rectangle,
                    },
                    result: match op.result {
                        ResultMapping::Void => CopyResult::Void,
                        ResultMapping::Bytes => CopyResult::Bytes,
                        ResultMapping::Packet { .. } => CopyResult::Packet,
                        ResultMapping::Bitmap { .. } => CopyResult::Bitmap,
                    },
                })
                .collect();
            Ok::<_, String>(ProjectedBorrowedCopy {
                descriptor: serde_json::to_string(&plan).map_err(|error| error.to_string())?,
                operations,
            })
        })
        .transpose()?;
    Ok(ProjectedBorrowedStorage {
        copy,
        context_effects,
        copy_only,
        evidence_dependencies: storage.dependencies,
    })
}

#[cfg(test)]
mod tests {
    use crate::codegen::com::{
        generate_com_interface_files, generate_complete_com_interface_files,
    };
    use crate::com_metadata::{borrowed as evidence, parse_com_interface};

    fn compare_public_baseline(name: &str, declarations: &str) {
        let Ok(root) = std::env::var("DYNWINRT_BORROWED_DECLARATION_BASELINE") else {
            return;
        };
        fn find(root: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
            for file in std::fs::read_dir(root).unwrap() {
                let file = file.unwrap();
                let path = file.path();
                if file.file_type().unwrap().is_dir() {
                    if let Some(found) = find(&path, name) {
                        return Some(found);
                    }
                } else if file.file_name() == format!("{name}.d.ts").as_str() {
                    return Some(path);
                }
            }
            None
        }
        let path = find(std::path::Path::new(&root), name).expect("baseline declaration");
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            declarations,
            "{name} public declarations must remain byte-for-byte unchanged"
        );
    }

    #[test]
    fn borrowed_copy_projection_is_bounded_and_renderer_is_ir_driven() {
        let Ok(paths) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        for (namespace, name, public_methods) in [
            (
                evidence::AUDIO,
                "IAudioRenderClient",
                vec!["writeFramesCopy", "writeSilence"],
            ),
            (
                evidence::AUDIO,
                "IAudioCaptureClient",
                vec!["readPacketCopy"],
            ),
            (evidence::WIC, "IWICBitmap", vec!["readLockedBgra8Copy"]),
            (
                evidence::MF,
                "IMFMediaBuffer",
                vec!["readCopy", "replaceCopy"],
            ),
        ] {
            let metadata = parse_com_interface(&paths, namespace, name)
                .unwrap()
                .unwrap();
            let output = generate_com_interface_files(&metadata, &paths).unwrap();
            compare_public_baseline(name, &output.dts);
            for method in public_methods {
                assert!(output.js.contains(&format!(" {method}(")));
                assert!(output.dts.contains(&format!(" {method}(")));
            }
            if evidence::is_copy_only(&metadata) {
                assert!(
                    !output.js.contains(".addMethodAt("),
                    "copy-only wrapper must not publish unsafe native methods"
                );
                assert!(!output.dts.contains("lock(") && !output.dts.contains("getBuffer("));
                assert!(generate_complete_com_interface_files(&metadata, &paths).is_err());
            } else {
                assert!(
                    output.dts.contains("lock("),
                    "preserve IWICBitmap's existing safe owned-lock acquisition"
                );
                assert!(generate_complete_com_interface_files(&metadata, &paths).is_ok());
            }
            let projected = super::super::project_com_interface(&metadata, &paths).unwrap();
            let mut js_projected =
                crate::codegen::com::javascript::overloads::finalize_js_interface(&projected)
                    .unwrap();
            let copy = js_projected
                .borrowed_storage
                .as_mut()
                .unwrap()
                .copy
                .as_mut()
                .unwrap();
            copy.operations[0].name = "renamedTransaction";
            let rendered =
                crate::codegen::com::javascript::render::render_com_interface(&js_projected)
                    .unwrap();
            assert!(rendered.js.contains(" renamedTransaction("));
            assert!(rendered.dts.contains(" renamedTransaction("));
            assert!(!rendered.js.contains("asPointerBigint"));
        }
        for name in ["IAudioClient", "IAudioClient2", "IAudioClient3"] {
            let metadata = parse_com_interface(&paths, evidence::AUDIO, name)
                .unwrap()
                .unwrap();
            let projected = super::super::project_com_interface(&metadata, &paths).unwrap();
            assert!(projected.borrowed_storage.as_ref().unwrap().copy.is_none());
            assert_eq!(
                projected
                    .borrowed_storage
                    .as_ref()
                    .unwrap()
                    .context_effects
                    .len(),
                if name == "IAudioClient3" { 3 } else { 2 }
            );
            let output = generate_complete_com_interface_files(&metadata, &paths).unwrap();
            compare_public_baseline(name, &output.dts);
            assert!(output.js.contains(".withContextEffect("));
            assert!(
                output.js.contains("audio-initialize") && output.js.contains("audio-get-service")
            );
            assert!(output.dts.contains("getMixFormat("));
        }
        for name in ["IMF2DBuffer", "IMF2DBuffer2"] {
            let metadata = parse_com_interface(&paths, evidence::MF, name)
                .unwrap()
                .unwrap();
            assert!(generate_com_interface_files(&metadata, &paths).is_err());
        }
    }

    #[test]
    fn single_com_session_shares_root_parse_dependencies_and_sha256_without_disk_fallback() {
        let Ok(paths) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let bytes = std::fs::read(&paths).unwrap();
        let (session, _hash) =
            crate::com_metadata::ComMetadataSession::from_single_bytes(bytes).unwrap();
        let render_client = crate::com_metadata::parse_com_interface_with_com_session(
            &session,
            evidence::AUDIO,
            "IAudioRenderClient",
        )
        .unwrap()
        .expect("parse IAudioRenderClient from ComMetadataSession");

        // Root parse, transitive dependency lookup (IAudioClient), and pinned SHA-256
        // verification must all succeed strictly from `session`'s in-memory bytes without
        // touching `winmd_paths` on disk.
        let output = crate::codegen::com::generate_com_interface_files_with_session(
            &render_client,
            "Z:\\nonexistent\\must_not_be_read.winmd",
            &session,
        )
        .expect("single ComMetadataSession must not fall back to disk reads");
        assert!(output.js.contains(" writeFramesCopy("));

        // Passing `session = None` alongside the valid on-disk Win32Metadata path must
        // fail closed rather than falling back to re-reading `paths` from disk.
        let no_session_err =
            super::super::project_com_interface_with_session(&render_client, &paths, None)
                .unwrap_err();
        assert!(
            no_session_err.contains("ComMetadataSession"),
            "unexpected error: {no_session_err}"
        );

        // Passing a different session's unpinned bytes alongside the valid on-disk path
        // must also fail closed on SHA-256 mismatch without reading `paths` from disk.
        let mut synthetic = windows_metadata::writer::File::new("Unpinned.winmd");
        synthetic.TypeDef(
            "Unpinned",
            "Dummy",
            windows_metadata::writer::TypeDefOrRef::default(),
            windows_metadata::TypeAttributes::Public,
        );
        let (unpinned_session, _) =
            crate::com_metadata::ComMetadataSession::from_single_bytes(synthetic.into_stream())
                .unwrap();
        let mismatch_err = crate::codegen::com::generate_com_interface_files_with_session(
            &render_client,
            &paths,
            &unpinned_session,
        )
        .unwrap_err();
        assert!(
            mismatch_err.contains("SHA256"),
            "unexpected error: {mismatch_err}"
        );
    }
}
