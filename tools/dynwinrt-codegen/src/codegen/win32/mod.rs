// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
mod aggregate_result_tests;
#[cfg(test)]
mod call_contract_tests;
#[cfg(test)]
mod flags_tests;
pub mod javascript;
#[cfg(test)]
mod metadata_semantics_tests;
mod model;
#[cfg(test)]
mod naming_tests;
#[cfg(test)]
mod native_call_outcome_tests;
mod parity;
#[cfg(test)]
mod projection_semantics_tests;
pub mod python;
#[cfg(test)]
mod result_policy_tests;
#[cfg(test)]
mod shape_tests;
pub mod shared;
#[cfg(test)]
pub(crate) mod test_support;

pub use javascript::ir;
pub(crate) use javascript::project;
pub(crate) use javascript::render;

pub use crate::win32_metadata::FlatFunctionIndex;
use crate::win32_metadata::RawApis;

pub use javascript::{GeneratedOutput, OmittedFunction, ProjectionResult};
pub use parity::verify_host_parity;
pub use python::{GeneratedPyOutput, PyProjectionResult};

pub fn validate_container(namespace: &str, name: &str) -> Result<(), String> {
    if name != "Apis" {
        return Err(format!(
            "Flat Win32 generation currently supports Apis containers, not {namespace}.{name}"
        ));
    }
    Ok(())
}

pub fn generate_apis_py_files(raw: &RawApis) -> (GeneratedPyOutput, Vec<OmittedFunction>) {
    python::generate_apis_files(raw)
}

pub fn project_apis_py(raw: &RawApis) -> PyProjectionResult {
    python::project_apis(raw)
}

pub fn generate_apis_files(
    raw: &RawApis,
    runtime_import: &str,
) -> (GeneratedOutput, Vec<OmittedFunction>) {
    let projection = project::project_apis(raw);
    let output = render::render(&projection.projected, runtime_import);
    (output, projection.omitted)
}

pub fn project_apis(raw: &RawApis) -> ProjectionResult {
    project::project_apis(raw)
}

pub fn validate_function(function: &crate::win32_metadata::RawFunction) -> Result<(), String> {
    if model::validate_enumeration(function).is_some() {
        return Ok(());
    }
    model::validate_function(function)
        .map(|_| ())
        .map_err(|e| e.reason)
}

#[cfg(test)]
pub(crate) fn validate_function_with_policy(
    function: &crate::win32_metadata::RawFunction,
    policy: &crate::win32_contracts::FunctionPolicy<'_>,
) -> Result<(), String> {
    model::validate_function_with_policy(function, policy)
        .map(|_| ())
        .map_err(|e| e.reason)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmittedExport {
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct GeneratedNamespace {
    pub namespace: String,
    /// Projected function symbol to original metadata name.
    pub functions: std::collections::BTreeMap<String, String>,
    pub js: String,
    pub dts: String,
    pub extra_files: Vec<(String, String)>,
    pub exports: Vec<String>,
    pub omissions: Vec<OmittedExport>,
}

pub fn has_flat_functions(
    winmd_paths: &str,
    namespace: &str,
    class_name: &str,
) -> Result<bool, String> {
    crate::win32_metadata::has_flat_functions(winmd_paths, namespace, class_name)
}

#[derive(Clone, Debug)]
pub struct GeneratedPyNamespace {
    pub namespace: String,
    /// Projected function symbol to original metadata name.
    pub functions: std::collections::BTreeMap<String, String>,
    pub py: String,
    pub pyi: String,
    pub exports: Vec<String>,
    pub omissions: Vec<OmittedExport>,
}

pub fn generate_namespace_py(
    winmd_paths: &str,
    namespace: &str,
) -> Result<GeneratedPyNamespace, String> {
    let raw = crate::win32_metadata::parse_apis(winmd_paths, namespace, "Apis")
        .ok_or_else(|| format!("win32.no-complete-exports: no DLL exports in {namespace}"))?;
    let projection = project_apis_py(&raw);
    if projection.complete_count() == 0 {
        return Err(format!(
            "win32.no-complete-exports: {namespace}; {}",
            projection
                .omitted
                .iter()
                .map(|o| format!("{}: {}", o.identity, o.reason))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let output = python::render_apis(&projection.projected);
    Ok(GeneratedPyNamespace {
        namespace: namespace.into(),
        functions: projection
            .projected
            .functions
            .iter()
            .flat_map(|f| {
                std::iter::once(&f.py_name)
                    .chain(&f.unicode_alias)
                    .map(|name| (name.clone(), f.metadata_name.clone()))
            })
            .chain(
                projection
                    .projected
                    .async_functions
                    .iter()
                    .map(|f| (f.py_name.clone(), f.metadata_name.clone())),
            )
            .chain(
                projection
                    .projected
                    .enumerations
                    .iter()
                    .map(|f| (f.name.clone(), f.kind.entry_point().to_owned())),
            )
            .collect(),
        py: output.py,
        pyi: output.pyi,
        exports: output.exports,
        omissions: projection
            .omitted
            .into_iter()
            .map(|o| OmittedExport {
                name: o
                    .identity
                    .rsplit("::")
                    .next()
                    .unwrap_or(&o.identity)
                    .to_string(),
                reason: o.reason,
            })
            .collect(),
    })
}

pub fn generate_namespace(
    winmd_paths: &str,
    namespace: &str,
    runtime_import: &str,
) -> Result<GeneratedNamespace, String> {
    let raw = crate::win32_metadata::parse_apis(winmd_paths, namespace, "Apis")
        .ok_or_else(|| format!("win32.no-complete-exports: no DLL exports in {namespace}"))?;
    let projection = project_apis(&raw);
    if projection.complete_count() == 0 {
        return Err(format!(
            "win32.no-complete-exports: {namespace}; {}",
            projection
                .omitted
                .iter()
                .map(|o| format!("{}: {}", o.identity, o.reason))
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    let output = render::render(&projection.projected, runtime_import);
    Ok(GeneratedNamespace {
        namespace: namespace.into(),
        functions: projection
            .projected
            .functions
            .iter()
            .flat_map(|f| {
                std::iter::once(&f.js_name)
                    .chain(&f.unicode_alias)
                    .map(|name| (name.clone(), f.metadata_name.clone()))
            })
            .chain(
                projection
                    .projected
                    .async_functions
                    .iter()
                    .map(|f| (f.js_name.clone(), f.metadata_name.clone())),
            )
            .chain(
                projection
                    .projected
                    .enumerations
                    .iter()
                    .map(|f| (f.name.clone(), f.kind.entry_point().to_owned())),
            )
            .collect(),
        js: output.js,
        dts: output.dts,
        extra_files: output.extra_files,
        exports: render::export_names(&projection.projected),
        omissions: projection
            .omitted
            .into_iter()
            .map(|o| OmittedExport {
                name: o
                    .identity
                    .rsplit("::")
                    .next()
                    .unwrap_or(&o.identity)
                    .to_string(),
                reason: o.reason,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::ir::{
        AbiType, Conversion, Direction as ProjectedDirection, ReturnShape, SurfaceType,
    };
    use super::test_support::{metadata, scalar, synthetic_function};
    use super::*;
    use crate::win32_metadata::{
        RawApis, RawArchitectures, RawBaseType, RawBuffer, RawBufferSize, RawCallingConvention,
        RawConstness, RawDirection, RawEnumMember, RawLayoutKind, RawNamedKind, RawNativeField,
        RawNativeLayout, RawNativeLayoutSet, RawPacking, RawParameter, RawScalar,
        RawStatusSemantics, RawType,
    };

    #[test]
    fn registry_projection_uses_immutable_plans_and_safe_pointers() {
        let Some(winmd) = metadata() else {
            return;
        };
        let raw =
            crate::win32_metadata::parse_apis(&winmd, "Windows.Win32.System.Registry", "Apis")
                .unwrap();
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(output.js.contains("DynWin32Function.bind"));
        assert!(!output.js.contains("DynWin32Unsafe"));
        assert!(!output.dts.contains("bigint | Buffer"));
        assert!(output.js.contains("exports.regOpenKeyExW"), "{omitted:#?}");
        assert!(output.js.contains("exports.regOpenKeyEx"), "{omitted:#?}");
    }

    #[test]
    fn fixed_buffer_projection_validates_minimum_storage() {
        let mut function = synthetic_function("ReadFourBytes");
        function.parameters.push(RawParameter {
            name: "buffer".into(),
            typ: RawType {
                base: RawBaseType::Scalar(RawScalar::U8),
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: Some(RawBuffer {
                element: scalar(RawScalar::U8),
                size: RawBufferSize::Constant(4),
            }),
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(output.js.contains("must contain at least 4 bytes"));
        assert!(output.js.contains("DynWin32.byteLength(buffer)"));
        assert!(!output.js.contains("buffer.byteLength"));
        assert!(!output.js.contains("value.byteLength"));
    }

    #[test]
    fn generated_headers_and_already_adjusted_imports_are_preserved() {
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![synthetic_function("Scalar")],
            constants: Vec::new(),
        };
        let import = "..\\..\\win32.js";
        let (output, omitted) = generate_apis_files(&raw, import);
        assert!(omitted.is_empty());
        assert!(output.js.starts_with("// Generated by dynwinrt-codegen"));
        assert!(output.dts.starts_with("// Generated by dynwinrt-codegen"));
        assert!(
            output
                .js
                .contains(&format!("require({:?})", "..\\..\\win32-abi.js"))
        );
        assert!(!output.js.contains("win32-unsafe"));
        assert!(!output.js.contains("win32/unsafe"));
        assert!(output.dts.contains(&format!("from {import:?}")));
        assert!(!output.dts.contains("win32-abi"));
        assert!(!output.dts.contains("win32-unsafe"));

        for (configured, expected_js, expected_dts) in [
            (
                "@microsoft/dynwinrt/win32",
                "@microsoft/dynwinrt/win32/abi",
                "@microsoft/dynwinrt/win32",
            ),
            (
                "@microsoft/dynwinrt/win32/abi",
                "@microsoft/dynwinrt/win32/abi",
                "@microsoft/dynwinrt/win32",
            ),
            (
                "@microsoft/dynwinrt/win32/unsafe",
                "@microsoft/dynwinrt/win32/abi",
                "@microsoft/dynwinrt/win32",
            ),
            (
                "../../dist/win32-abi.js",
                "../../dist/win32-abi.js",
                "../../dist/win32.js",
            ),
            (
                "../../dist/win32-unsafe.js",
                "../../dist/win32-abi.js",
                "../../dist/win32.js",
            ),
        ] {
            let (normalized, omitted) = generate_apis_files(&raw, configured);
            assert!(omitted.is_empty());
            assert!(
                normalized.js.contains(&format!("require({expected_js:?})")),
                "configured={configured}\n{}",
                normalized.js
            );
            assert!(!normalized.js.contains("win32/unsafe"));
            assert!(!normalized.js.contains("win32-unsafe"));
            assert!(
                normalized.dts.contains(&format!("from {expected_dts:?}")),
                "configured={configured}\n{}",
                normalized.dts
            );
            assert!(!normalized.dts.contains("/win32/abi"));
            assert!(!normalized.dts.contains("win32-abi.js"));
        }
    }

    #[test]
    fn scalar_pointer_storage_uses_bounded_native_allocation() {
        let mut function = synthetic_function("ReadScalar");
        function.parameters.push(RawParameter {
            name: "value".into(),
            typ: RawType {
                base: RawBaseType::Scalar(RawScalar::I32),
                pointer_depth: 1,
                constness: RawConstness::Const,
            },
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let (output, omitted) = generate_apis_files(
            &RawApis {
                namespace: "Tests".into(),
                class_name: "Apis".into(),
                functions: vec![function],
                constants: Vec::new(),
            },
            "@microsoft/dynwinrt/win32",
        );
        assert!(omitted.is_empty(), "{omitted:?}");
        assert!(output.js.contains("DynWin32.allocateBuffer(4)"));
        assert!(!output.js.contains("Buffer.alloc("));
        assert!(!output.js.contains(".subarray("));
    }

    #[test]
    fn duplicate_exports_fail_closed_before_rendering() {
        let function = synthetic_function("Duplicate");
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function.clone(), function],
            constants: Vec::new(),
        };
        let projection = project_apis(&raw);
        assert_eq!(projection.complete_count(), 0);
        assert_eq!(projection.omitted.len(), 2);
        assert!(
            projection
                .omitted
                .iter()
                .all(|omission| omission.reason.contains("collision"))
        );
    }

    #[test]
    fn by_value_inout_handle_remains_a_direct_input() {
        let mut function = synthetic_function("SyntheticByValueInOutHandle");
        function.parameters.push(RawParameter {
            name: "hFindFile".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Windows.Win32.Foundation".into(),
                    name: "HANDLE".into(),
                    kind: RawNamedKind::Handle {
                        cleanup: Some("CloseHandle".into()),
                    },
                },
                pointer_depth: 0,
                constness: RawConstness::Unspecified,
            },
            direction: RawDirection::InOut,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(
            output
                .js
                .contains(r#"_p("handle", "in", { resourceCleanup: "closeHandle" })"#)
        );
        assert!(!output.dts.contains("readonly hFindFile"));
    }

    #[test]
    fn bool_failure_rule_precedes_owned_output_adoption() {
        let mut function = synthetic_function("OpenToken");
        function.return_type = scalar(RawScalar::Bool32);
        function.parameters.push(RawParameter {
            name: "token".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Windows.Win32.Foundation".into(),
                    name: "HANDLE".into(),
                    kind: RawNamedKind::Handle {
                        cleanup: Some("CloseHandle".into()),
                    },
                },
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: Some("CloseHandle".into()),
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(output.js.contains(r#"successRule: "nonzero""#));
    }

    #[test]
    fn generic_handle_output_without_function_cleanup_fails_closed() {
        let mut function = synthetic_function("LsaConnectUntrusted");
        function.parameters.push(RawParameter {
            name: "handle".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Windows.Win32.Foundation".into(),
                    name: "HANDLE".into(),
                    kind: RawNamedKind::Handle {
                        cleanup: Some("CloseHandle".into()),
                    },
                },
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let projection = project_apis(&raw);
        assert_eq!(projection.complete_count(), 0);
        assert_eq!(
            serde_json::to_value(projection.omitted[0].code).unwrap(),
            "missing_handle_out_ownership"
        );
        assert!(
            projection.omitted[0]
                .reason
                .contains("function-specific ownership")
        );
    }

    #[test]
    fn owning_inout_handle_fails_closed() {
        let mut function = synthetic_function("ReplaceHandle");
        function.parameters.push(RawParameter {
            name: "handle".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Windows.Win32.Foundation".into(),
                    name: "HANDLE".into(),
                    kind: RawNamedKind::Handle {
                        cleanup: Some("CloseHandle".into()),
                    },
                },
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::InOut,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: Some("CloseHandle".into()),
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let projection = project_apis(&raw);
        assert_eq!(projection.complete_count(), 0);
        assert!(projection.omitted[0].reason.contains("owning InOut handle"));
    }

    #[test]
    fn ntstatus_uses_signed_nonnegative_success() {
        let mut function = synthetic_function("NtFunction");
        function.return_type = scalar(RawScalar::I32);
        function.return_status = RawStatusSemantics::SignedNonNegativeIsSuccess;
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(output.js.contains(r#"successRule: "nonnegative""#));
    }

    #[test]
    fn nullable_handle_uses_the_explicit_null_contract() {
        let mut function = synthetic_function("OptionalWindow");
        function.parameters.push(RawParameter {
            name: "hWnd".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Windows.Win32.Foundation".into(),
                    name: "HWND".into(),
                    kind: RawNamedKind::Handle { cleanup: None },
                },
                pointer_depth: 0,
                constness: RawConstness::Unspecified,
            },
            direction: RawDirection::In,
            nullable: true,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(output.js.contains("DynWin32.handle(hWnd, true)"));
        assert!(
            output
                .dts
                .contains("hWnd: DynWin32HandleInput<'HWND'> | null")
        );
        assert!(
            output
                .dts
                .contains("export type HWND = DynWin32Handle<'HWND'>")
        );
    }

    #[test]
    fn cdecl_is_preserved_and_variadic_functions_fail_closed() {
        let mut function = synthetic_function("CdeclScalar");
        function.calling_convention = RawCallingConvention::Cdecl;
        function.parameters.push(RawParameter {
            name: "value".into(),
            typ: scalar(RawScalar::F32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        function.return_type = scalar(RawScalar::F32);
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function.clone()],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(output.js.contains(r#"callingConvention: "cdecl""#));

        function.variadic = true;
        let projection = project_apis(&RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        });
        assert_eq!(projection.complete_count(), 0);
        assert!(projection.omitted[0].reason.contains("variadic"));
    }

    fn point_layout(bitfield: bool) -> RawNativeLayoutSet {
        let fields = ["x", "y"]
            .into_iter()
            .map(|name| RawNativeField {
                name: name.into(),
                typ: scalar(RawScalar::I32),
                fixed_count: None,
                bitfield,
                flexible_array: false,
            })
            .collect();
        RawNativeLayoutSet {
            evidence: None,
            recursive: false,
            variants: vec![RawNativeLayout {
                architectures: RawArchitectures {
                    x86: true,
                    x64: true,
                    arm64: true,
                },
                kind: RawLayoutKind::Sequential,
                packing: RawPacking::Default,
                declared_size: None,
                forced_alignment: None,
                fields,
            }],
        }
    }

    #[test]
    fn native_struct_pointer_projects_typed_aligned_storage() {
        let mut function = synthetic_function("OffsetPoint");
        function.parameters.push(RawParameter {
            name: "point".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Tests".into(),
                    name: "POINT".into(),
                    kind: RawNamedKind::NativeStruct {
                        layout: Box::new(point_layout(false)),
                    },
                },
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::InOut,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty(), "{omitted:#?}");
        assert!(output.js.contains("DynWin32.createNativeStruct"));
        assert!(
            output
                .js
                .contains("DynWin32.nativeStruct(_unwrapNativeStruct(point)")
        );
        assert!(
            output
                .dts
                .contains("createPOINT(initOrBytes?: Buffer | Uint8Array | POINTInit): POINT")
        );
    }

    #[test]
    fn native_bitfield_layout_fails_closed() {
        let mut function = synthetic_function("Bitfield");
        function.parameters.push(RawParameter {
            name: "value".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Tests".into(),
                    name: "BITS".into(),
                    kind: RawNamedKind::NativeStruct {
                        layout: Box::new(point_layout(true)),
                    },
                },
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let projection = project_apis(&RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        });
        assert_eq!(projection.complete_count(), 0);
        assert!(projection.omitted[0].reason.contains("bitfield"));
    }

    #[test]
    fn zero_argument_native_struct_return_declares_its_layout() {
        let mut function = synthetic_function("GetPoint");
        function.return_type = RawType {
            base: RawBaseType::Named {
                namespace: "Tests".into(),
                name: "POINT".into(),
                kind: RawNamedKind::NativeStruct {
                    layout: Box::new(point_layout(false)),
                },
            },
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty(), "{omitted:#?}");
        assert!(output.js.contains("const _nativeLayout_POINT"));
        assert!(
            output
                .js
                .contains("DynWin32.toNativeStruct(_return, _nativeLayout_POINT)")
        );
        assert!(
            output
                .js
                .contains("returnAggregateDescriptor: _nativeLayout_POINT,")
        );
        assert_eq!(output.js.matches(r#"{"name":"Tests.POINT""#).count(), 1);
    }

    #[test]
    fn by_value_aggregate_plans_reuse_module_layout_constant_without_duplicating_json() {
        let point_type = || RawType {
            base: RawBaseType::Named {
                namespace: "Tests".into(),
                name: "POINT".into(),
                kind: RawNamedKind::NativeStruct {
                    layout: Box::new(point_layout(false)),
                },
            },
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        let mut transform = synthetic_function("TransformPoint");
        transform.return_type = point_type();
        transform.parameters.push(RawParameter {
            name: "first".into(),
            typ: point_type(),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        transform.parameters.push(RawParameter {
            name: "second".into(),
            typ: point_type(),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let mut measure = synthetic_function("MeasurePoint");
        measure.parameters.push(RawParameter {
            name: "pt".into(),
            typ: point_type(),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![transform, measure],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty(), "{omitted:#?}");
        assert_eq!(
            output.js.matches(r#"{"name":"Tests.POINT""#).count(),
            1,
            "aggregate JSON descriptor must be hoisted once:\n{}",
            output.js
        );
        assert_eq!(
            output
                .js
                .matches("aggregateDescriptor: _nativeLayout_POINT")
                .count(),
            3
        );
        assert_eq!(
            output
                .js
                .matches("returnAggregateDescriptor: _nativeLayout_POINT,")
                .count(),
            1
        );
        assert!(!output.js.contains("aggregateDescriptor: '"));
        assert!(!output.js.contains("returnAggregateDescriptor: '"));
        test_support::run_js(
            &output,
            r#"
const assert = require('node:assert/strict')
const descriptors = []
const runtime = {
  DynWin32: {
    createNativeStruct(descriptor) { descriptors.push(descriptor); return { descriptor } },
    assertNativeStructLayout(value, descriptor) { descriptors.push(descriptor); assert.equal(value.descriptor, descriptor) },
    nativeStructValue(value, descriptor) { descriptors.push(descriptor); return value },
    toNativeStruct(value, descriptor) { descriptors.push(descriptor); return { descriptor, raw: value } },
    toNumber: (value) => value,
  },
  DynWin32Function: {
    bind(spec) {
      for (const parameter of spec.parameters) descriptors.push(parameter.aggregateDescriptor)
      if (spec.returnAggregateDescriptor !== undefined) descriptors.push(spec.returnAggregateDescriptor)
      return {
        invoke(args) { return { returnValue: args.length, outputs: [] } },
        invokeU32(args) { return args.length },
        invokeI32(args) { return args.length },
        invokeBool32() { return true },
        invokeVoid() {},
      }
    },
  },
}
"#,
            r#"
const pt = projected.createPOINT()
const out = projected.transformPoint(pt, pt)
assert.equal(out.nativeStruct.raw, 2)
assert.equal(projected.measurePoint(pt), 1)
assert.ok(descriptors.length >= 8)
for (const entry of descriptors) {
  assert.equal(entry, descriptors[0])
  assert.equal(JSON.parse(entry).name, 'Tests.POINT')
}
"#,
        );
    }

    #[test]
    fn one_byte_metadata_bool_is_not_win32_bool() {
        let mut function = synthetic_function("Boolean8");
        function.parameters.push(RawParameter {
            name: "value".into(),
            typ: scalar(RawScalar::Bool8),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        function.return_type = scalar(RawScalar::Bool8);
        let (output, omitted) = generate_apis_files(
            &RawApis {
                namespace: "Tests".into(),
                class_name: "Apis".into(),
                functions: vec![function],
                constants: Vec::new(),
            },
            "@microsoft/dynwinrt/win32",
        );
        assert!(omitted.is_empty());
        assert!(output.js.contains("_p(\"u8\")"));
        assert!(output.js.contains("DynWin32.bool8(value)"));
        assert!(output.dts.contains("boolean8(value: boolean): boolean"));
    }

    #[test]
    fn scalar_returns_preserve_exact_abi_widths_and_js_shapes() {
        let cases = [
            ("ReturnI8", RawScalar::I8, AbiType::I8, SurfaceType::Number),
            ("ReturnU8", RawScalar::U8, AbiType::U8, SurfaceType::Number),
            (
                "ReturnU16",
                RawScalar::U16,
                AbiType::U16,
                SurfaceType::Number,
            ),
            (
                "ReturnI32",
                RawScalar::I32,
                AbiType::I32,
                SurfaceType::Number,
            ),
            (
                "ReturnU32",
                RawScalar::U32,
                AbiType::U32,
                SurfaceType::Number,
            ),
            (
                "ReturnChar16",
                RawScalar::Char16,
                AbiType::U16,
                SurfaceType::Number,
            ),
            (
                "ReturnNativeIsize",
                RawScalar::NativeIsize,
                AbiType::I64,
                SurfaceType::BigInt,
            ),
            (
                "ReturnNativeUsize",
                RawScalar::NativeUsize,
                AbiType::U64,
                SurfaceType::BigInt,
            ),
            (
                "ReturnI16",
                RawScalar::I16,
                AbiType::I16,
                SurfaceType::Number,
            ),
            (
                "ReturnI64",
                RawScalar::I64,
                AbiType::I64,
                SurfaceType::BigInt,
            ),
            (
                "ReturnU64",
                RawScalar::U64,
                AbiType::U64,
                SurfaceType::BigInt,
            ),
            (
                "ReturnF32",
                RawScalar::F32,
                AbiType::F32,
                SurfaceType::Number,
            ),
            (
                "ReturnF64",
                RawScalar::F64,
                AbiType::F64,
                SurfaceType::Number,
            ),
        ];
        let functions = cases
            .iter()
            .map(|(name, scalar, _, _)| {
                let mut function = synthetic_function(name);
                function.return_type = self::scalar(*scalar);
                function
            })
            .collect();
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions,
            constants: Vec::new(),
        };

        let projection = project_apis(&raw);
        assert!(projection.omitted.is_empty());
        for (name, _, abi, surface) in &cases {
            let function = projection
                .projected
                .functions
                .iter()
                .find(|function| function.metadata_name == *name)
                .unwrap();
            assert_eq!(function.runtime.return_abi, Some(*abi));
            assert!(matches!(
                &function.return_shape,
                ReturnShape::Direct { typ, conversion, may_be_unavailable: false } if typ == surface
                    && *conversion == if *surface == SurfaceType::BigInt { Conversion::BigInt } else { Conversion::Number }
            ));
        }

        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        for abi in [
            "i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "f32", "f64",
        ] {
            assert!(output.js.contains(&format!("returnType: \"{abi}\"")));
        }
        assert!(output.js.contains("return DynWin32.toBigint(_return)"));
        assert!(output.dts.contains("returnI8(): number"));
        assert!(output.dts.contains("returnI16(): number"));
        assert!(output.dts.contains("returnI64(): bigint"));
        assert!(output.dts.contains("returnU64(): bigint"));
        assert!(output.dts.contains("returnF32(): number"));
        assert!(output.dts.contains("returnF64(): number"));
        assert!(output.dts.contains("returnNativeIsize(): bigint"));
        assert!(output.dts.contains("returnNativeUsize(): bigint"));
    }

    #[test]
    fn bool32_return_and_output_project_as_booleans() {
        let mut direct = synthetic_function("ReturnsBool32");
        direct.return_type = scalar(RawScalar::Bool32);

        let mut output = synthetic_function("GetFlag");
        output.return_type = RawType {
            base: RawBaseType::Void,
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        output.parameters.push(RawParameter {
            name: "enabled".into(),
            typ: RawType {
                base: RawBaseType::Scalar(RawScalar::Bool32),
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });

        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![direct, output],
            constants: Vec::new(),
        };
        let projection = project_apis(&raw);
        assert!(projection.omitted.is_empty());
        let get_flag = projection
            .projected
            .functions
            .iter()
            .find(|function| function.metadata_name == "GetFlag")
            .unwrap();
        assert_eq!(
            get_flag.runtime.parameters[0].direction,
            ProjectedDirection::Out
        );
        assert!(matches!(
            &get_flag.return_shape,
            ReturnShape::Object { outputs, .. }
                if outputs.len() == 1
                    && outputs[0].typ == SurfaceType::Boolean
                    && outputs[0].conversion == Conversion::Boolean
        ));

        let (generated, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(
            generated
                .js
                .contains("return _bindReturnsBool32Plan().invokeBool32([])"),
            "{}",
            generated.js
        );
        assert!(
            generated
                .js
                .contains("enabled: DynWin32.toBoolean(_outputs[0])")
        );
        assert!(generated.dts.contains("returnsBool32(): boolean"));
        assert!(
            generated
                .dts
                .contains("getFlag(): { readonly enabled: boolean }")
        );
    }

    #[test]
    fn no_argument_void_returns_omit_result_fields() {
        let void_type = RawType {
            base: RawBaseType::Void,
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };
        let mut no_outputs = synthetic_function("VoidNoOutputs");
        no_outputs.return_type = void_type.clone();

        let mut with_output = synthetic_function("VoidWithOutput");
        with_output.return_type = void_type;
        with_output.parameters.push(RawParameter {
            name: "value".into(),
            typ: RawType {
                base: RawBaseType::Scalar(RawScalar::U32),
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![no_outputs, with_output],
            constants: Vec::new(),
        };

        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(!output.js.contains("returnType:"));
        assert!(output.js.contains("return undefined"));
        assert!(output.dts.contains("voidNoOutputs(): void"));
        assert!(
            output
                .dts
                .contains("voidWithOutput(): { readonly value: number }")
        );
        assert!(!output.dts.contains("readonly result"));
    }

    #[test]
    fn unknown_by_value_type_fails_but_explicit_data_pointer_is_safe() {
        let mut unknown = synthetic_function("UnknownValue");
        unknown.parameters.push(RawParameter {
            name: "value".into(),
            typ: RawType {
                base: RawBaseType::Unknown("missing native definition".into()),
                pointer_depth: 0,
                constness: RawConstness::Unspecified,
            },
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });

        let mut pointer = synthetic_function("OpaquePointer");
        pointer.parameters.push(RawParameter {
            name: "data".into(),
            typ: RawType {
                base: RawBaseType::Named {
                    namespace: "Tests".into(),
                    name: "PVOID".into(),
                    kind: RawNamedKind::DataPointer,
                },
                pointer_depth: 0,
                constness: RawConstness::Const,
            },
            direction: RawDirection::In,
            nullable: true,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });

        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![unknown, pointer],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert_eq!(omitted.len(), 1, "{omitted:#?}");
        assert!(omitted[0].reason.contains("native type is unknown"));
        assert!(!output.js.contains("unknownValue"));
        assert!(output.js.contains("DynWin32.dataPointer(data, true)"));
        assert!(
            output
                .dts
                .contains("opaquePointer(data: Buffer | Uint8Array | null): number")
        );
    }

    #[test]
    fn pointer_returns_require_explicit_lifetime_and_cleanup() {
        let pointer_type = RawType {
            base: RawBaseType::Named {
                namespace: "Tests".into(),
                name: "PVOID".into(),
                kind: RawNamedKind::DataPointer,
            },
            pointer_depth: 0,
            constness: RawConstness::Mutable,
        };
        let mut unowned = synthetic_function("UnownedPointer");
        unowned.return_type = pointer_type.clone();

        let mut owned = synthetic_function("OwnedPointer");
        owned.return_type = pointer_type;
        owned.return_free_with = Some("LocalFree".into());

        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![unowned, owned],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert_eq!(omitted.len(), 1, "{omitted:#?}");
        assert!(
            omitted[0]
                .reason
                .contains("pointer return lifetime and ownership")
        );
        assert!(!output.js.contains("unownedPointer"));
        assert!(output.js.contains("returnCleanup: \"localFree\""));
        assert!(output.js.contains(
            "return DynWin32.isUnavailable(_return) ? null : (DynWin32.toResource(_return))"
        ));
        assert!(
            output
                .dts
                .contains("ownedPointer(): DynWin32Resource | null")
        );
    }

    #[test]
    fn pointer_depth_two_fails_closed_before_rendering() {
        let mut function = synthetic_function("DoublePointerOutput");
        function.parameters.push(RawParameter {
            name: "values".into(),
            typ: RawType {
                base: RawBaseType::Scalar(RawScalar::U32),
                pointer_depth: 2,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let projection = project_apis(&RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        });
        assert_eq!(projection.complete_count(), 0);
        assert_eq!(projection.omitted.len(), 1);
        assert!(
            projection.omitted[0]
                .reason
                .contains("unsupported scalar pointer depth 2")
        );
    }

    #[test]
    fn counted_buffer_hides_and_derives_its_element_count() {
        let mut function = synthetic_function("WriteWords");
        function.parameters = vec![
            RawParameter {
                name: "values".into(),
                typ: RawType {
                    base: RawBaseType::Scalar(RawScalar::U16),
                    pointer_depth: 1,
                    constness: RawConstness::Const,
                },
                direction: RawDirection::In,
                nullable: false,
                reserved: false,
                null_null_terminated: false,
                buffer: Some(RawBuffer {
                    element: scalar(RawScalar::U16),
                    size: RawBufferSize::ElementCountParam(1),
                }),
                free_with: None,
            },
            RawParameter {
                name: "count".into(),
                typ: scalar(RawScalar::U32),
                direction: RawDirection::In,
                nullable: false,
                reserved: false,
                null_null_terminated: false,
                buffer: None,
                free_with: None,
            },
        ];
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(output.js.contains("_bufferCount(values, 2)"));
        assert!(
            output
                .dts
                .contains("writeWords(values: Buffer | Uint8Array): number")
        );
        assert!(!output.dts.contains("count: number"));
    }

    fn enum_type(namespace: &str, name: &str, underlying: RawScalar) -> RawType {
        RawType {
            base: RawBaseType::Named {
                namespace: namespace.into(),
                name: name.into(),
                kind: RawNamedKind::Enum {
                    underlying,
                    members: vec![
                        RawEnumMember {
                            name: "NONE".into(),
                            value: 0,
                        },
                        RawEnumMember {
                            name: "HIGH_BIT".into(),
                            value: 0x8000_0000,
                        },
                    ],
                    is_flags: true,
                },
            },
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        }
    }

    #[test]
    fn unsigned_enum_high_bit_preserves_u32_abi_and_value() {
        let mut function = synthetic_function("SetSecurity");
        function.parameters.push(RawParameter {
            name: "securityInformation".into(),
            typ: enum_type("Tests.Security", "SECURITY_INFORMATION", RawScalar::U32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        };
        let projection = project_apis(&raw);
        assert!(projection.omitted.is_empty());
        let projected = &projection.projected.functions[0];
        assert_eq!(projected.runtime.parameters[0].abi, AbiType::U32);
        assert!(matches!(
            projected.inputs[0],
            super::ir::InputExpression::Surface {
                conversion: Conversion::U32Flags,
                ..
            }
        ));

        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(output.js.contains("_u32Flags(securityInformation)"));
        let enum_js = output
            .extra_files
            .iter()
            .find(|(name, _)| name == "SECURITY_INFORMATION.js")
            .map(|(_, content)| content)
            .unwrap();
        assert!(enum_js.contains("HIGH_BIT: 2147483648"));
    }

    #[test]
    fn enum_simple_name_collisions_fail_closed() {
        let mut first = synthetic_function("UseFirstMode");
        first.parameters.push(RawParameter {
            name: "mode".into(),
            typ: enum_type("Tests.First", "MODE", RawScalar::U32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let mut second = synthetic_function("UseSecondMode");
        second.parameters.push(RawParameter {
            name: "mode".into(),
            typ: enum_type("Tests.Second", "MODE", RawScalar::U32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });

        let projection = project_apis(&RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![first, second],
            constants: Vec::new(),
        });
        assert_eq!(projection.complete_count(), 0);
        assert_eq!(projection.omitted.len(), 2);
        assert!(
            projection
                .omitted
                .iter()
                .all(|omission| { omission.reason.contains("enum simple name is ambiguous") })
        );
    }

    #[test]
    fn unsupported_enum_underlying_type_fails_closed() {
        use super::test_support::{apis, parameter};

        let wide = enum_type("Tests", "LARGE_ENUM", RawScalar::U64);
        let mut returned = synthetic_function("LargeEnum");
        returned.return_type = wide.clone();
        let mut functions = vec![returned];
        for (name, size) in [
            ("ByValue", None),
            ("Fixed", Some(RawBufferSize::Constant(4))),
            ("Bytes", Some(RawBufferSize::ByteCountParam(1))),
        ] {
            let mut function = synthetic_function(name);
            function
                .parameters
                .push(parameter("values", wide.clone(), RawDirection::In));
            if let Some(size) = size {
                let values = &mut function.parameters[0];
                values.typ.pointer_depth = 1;
                values.buffer = Some(RawBuffer {
                    element: wide.clone(),
                    size: size.clone(),
                });
                if matches!(size, RawBufferSize::ByteCountParam(_)) {
                    function.parameters.push(parameter(
                        "len",
                        scalar(RawScalar::U32),
                        RawDirection::In,
                    ));
                }
            }
            functions.push(function);
        }
        let raw = apis(functions);
        let projection = project_apis(&raw);
        verify_host_parity(&projection, &project_apis_py(&raw)).unwrap();
        assert_eq!(projection.complete_count(), 0);
        assert_eq!(projection.omitted.len(), raw.functions.len());
        for omission in projection.omitted {
            assert_eq!(
                serde_json::to_value(omission.code).unwrap(),
                "enum_abi",
                "{omission:?}"
            );
            assert_eq!(
                omission.reason,
                "enum underlying type is not representable as a JS number enum"
            );
        }
    }

    #[test]
    fn generation_is_deterministic_without_renderer_snapshots() {
        let mut enum_function = synthetic_function("SetSecurity");
        enum_function.parameters.push(RawParameter {
            name: "securityInformation".into(),
            typ: enum_type("Tests", "SECURITY_INFORMATION", RawScalar::U32),
            direction: RawDirection::In,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![synthetic_function("Zulu"), enum_function],
            constants: Vec::new(),
        };
        let first = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        let second = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert_eq!(first, second);
    }

    #[test]
    fn repeated_plans_share_contract_strings_but_not_function_bindings() {
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![synthetic_function("First"), synthetic_function("Second")],
            constants: Vec::new(),
        };
        let (js, _) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        let (py, _) = generate_apis_py_files(&raw);
        assert_eq!(js.js.matches("const _cc").count(), 1);
        assert_eq!(js.js.matches("callContractDescriptor: _cc0,").count(), 2);
        assert_eq!(py.py.matches("_CC0 = ").count(), 1);
        assert_eq!(
            py.py.matches("\"call_contract_descriptor\": _CC0,").count(),
            2
        );
        assert!(!js.js.contains("callingConvention: \"system\""));
        assert!(!py.py.contains("\"calling_convention\": \"system\""));
        for name in ["First", "Second"] {
            assert!(js.js.contains(&format!("_bind{name}Plan()")));
            assert!(py.py.contains(&format!("_bind_{name}_plan()")));
        }
    }

    #[test]
    fn primitive_scalar_wrappers_use_plan_capabilities_without_retrying_errors() {
        use super::test_support::{apis, parameter};
        let mut tick = synthetic_function("GetTickCount64");
        tick.return_type = scalar(RawScalar::U64);
        let mut pair = synthetic_function("Pair");
        pair.parameters = vec![
            parameter("left", scalar(RawScalar::I32), RawDirection::In),
            parameter("right", scalar(RawScalar::U32), RawDirection::In),
        ];
        pair.return_type = scalar(RawScalar::I32);
        let mut captured = synthetic_function("Captured");
        captured.return_type = scalar(RawScalar::U64);
        captured.supports_last_error = true;
        let (output, omitted) = generate_apis_files(
            &apis(vec![tick, pair, captured]),
            "@microsoft/dynwinrt/win32",
        );
        assert!(omitted.is_empty(), "{omitted:?}");
        test_support::run_js(
            &output,
            r#"
const assert = require('node:assert/strict')
const runtime = {
  DynWin32: { toBigint: BigInt },
  DynWin32Function: {
    bind(spec) {
      return {
        invoke() {
          assert.equal(spec.entryPoint, 'Captured')
          return { returnValue: 3n, outputs: [], lastError: 7 }
        },
        invokeScalar(args) {
          if (spec.entryPoint === 'GetTickCount64') return 1n << 63n
          assert.equal(spec.entryPoint, 'Pair')
          if (args[0] === 9) throw new Error('no retry')
          assert.deepEqual([...args], [-1, 4294967295])
          return -2
        },
        invokeU32() {}, invokeI32() { assert.fail() }, invokeBool32() {}, invokeVoid() {},
      }
    },
  },
}
"#,
            r#"
assert.equal(projected.getTickCount64(), 1n << 63n)
assert.equal(projected.pair(-1, 4294967295), -2)
assert.throws(() => projected.pair(9, 0), /no retry/)
assert.equal(projected.captured().lastError, 7)
"#,
        );
        test_support::run_js(
            &output,
            r#"
const assert = require('node:assert/strict')
const runtime = {
  DynWin32: { toBigint: v => v.bits, i32: i => ({ i }), u32: u => ({ u }) },
  DynWin32Function: {
    bind(spec) {
      return {
        invoke() { return { returnValue: { bits: 1n << 63n }, outputs: [] } },
        invokeI32(args) { assert.deepEqual([...args], [{ i: -1 }, { u: 4294967295 }]); return -2 },
        invokeU32() {}, invokeBool32() {}, invokeVoid() {},
      }
    },
  },
}
"#,
            r#"
assert.equal(projected.getTickCount64(), 1n << 63n)
assert.equal(projected.pair(-1, 4294967295), -2)
"#,
        );
    }

    #[test]
    fn direct_scalar_rendering_uses_fast_invokes_only_for_guaranteed_zero_out_plans() {
        let mut u32_fn = synthetic_function("GetCurrentProcessId");
        u32_fn.return_type = scalar(RawScalar::U32);

        let mut i32_status = synthetic_function("QueryStatus");
        i32_status.return_type = scalar(RawScalar::I32);
        i32_status.return_status = RawStatusSemantics::SignedNonNegativeIsSuccess;

        let mut bool32_fn = synthetic_function("IsActive");
        bool32_fn.return_type = scalar(RawScalar::Bool32);

        let mut void_fn = synthetic_function("FlushState");
        void_fn.return_type = RawType {
            base: RawBaseType::Void,
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        };

        let mut last_error_fn = synthetic_function("CheckWithLastError");
        last_error_fn.return_type = scalar(RawScalar::Bool32);
        last_error_fn.supports_last_error = true;

        let mut with_out_fn = synthetic_function("ReadOut");
        with_out_fn.return_type = scalar(RawScalar::U32);
        with_out_fn.parameters.push(RawParameter {
            name: "value".into(),
            typ: RawType {
                base: RawBaseType::Scalar(RawScalar::U32),
                pointer_depth: 1,
                constness: RawConstness::Mutable,
            },
            direction: RawDirection::Out,
            nullable: false,
            reserved: false,
            null_null_terminated: false,
            buffer: None,
            free_with: None,
        });

        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![
                u32_fn,
                i32_status,
                bool32_fn,
                void_fn,
                last_error_fn,
                with_out_fn,
            ],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty());
        assert!(
            output
                .js
                .contains("return _bindGetCurrentProcessIdPlan().invokeU32([])"),
            "{}",
            output.js
        );
        assert!(
            output
                .js
                .contains("status: _bindQueryStatusPlan().invokeI32([])"),
            "{}",
            output.js
        );
        assert!(
            output
                .js
                .contains("return _bindIsActivePlan().invokeBool32([])"),
            "{}",
            output.js
        );
        assert!(
            output
                .js
                .contains("_bindFlushStatePlan().invokeVoid([])\n  return undefined"),
            "{}",
            output.js
        );
        // captureLastError and out-param plans must stay on .invoke(...)
        assert!(
            output
                .js
                .contains("_bindCheckWithLastErrorPlan().invoke([])"),
            "{}",
            output.js
        );
        assert!(
            output.js.contains("_bindReadOutPlan().invoke([])"),
            "{}",
            output.js
        );
        assert!(
            output.js.contains("function __dynwinrtBindDirectPlan(fn)"),
            "{}",
            output.js
        );

        // (a) P2+ runtime mock: direct scalar methods are invoked directly without calling invoke().
        test_support::run_js(
            &output,
            r#"
const assert = require('node:assert/strict')
const called = []
const runtime = {
  DynWin32: { toNumber: Number, toBoolean: Boolean },
  DynWin32Function: {
    bind(spec) {
      return {
        invoke() { called.push('invoke:' + spec.entryPoint); throw new Error('direct plan must not call invoke() on P2+ runtime') },
        invokeU32() { called.push('invokeU32:' + spec.entryPoint); return 4242 },
        invokeI32() { called.push('invokeI32:' + spec.entryPoint); return 7 },
        invokeBool32() { called.push('invokeBool32:' + spec.entryPoint); return true },
        invokeVoid() { called.push('invokeVoid:' + spec.entryPoint) },
      }
    },
  },
}
"#,
            r#"
assert.equal(projected.getCurrentProcessId(), 4242)
assert.deepEqual({ ...projected.queryStatus() }, { status: 7 })
assert.equal(projected.isActive(), true)
assert.equal(projected.flushState(), undefined)
assert.deepEqual(called, [
  'invokeU32:GetCurrentProcessId',
  'invokeI32:QueryStatus',
  'invokeBool32:IsActive',
  'invokeVoid:FlushState',
])
"#,
        );

        // (b) Pre-P2 invoke()-only runtime mock: falls back cleanly without throwing TypeError.
        test_support::run_js(
            &output,
            r#"
const assert = require('node:assert/strict')
const called = []
const runtime = {
  DynWin32: { toNumber: Number, toBoolean: Boolean },
  DynWin32Function: {
    bind(spec) {
      return {
        invoke() {
          called.push('invoke:' + spec.entryPoint)
          if (spec.entryPoint === 'GetCurrentProcessId') return { returnValue: 9001, outputs: [] }
          if (spec.entryPoint === 'QueryStatus') return { returnValue: 3, outputs: [] }
          if (spec.entryPoint === 'IsActive') return { returnValue: 1, outputs: [] }
          return { returnValue: null, outputs: [] }
        },
      }
    },
  },
}
"#,
            r#"
assert.equal(projected.getCurrentProcessId(), 9001)
assert.deepEqual({ ...projected.queryStatus() }, { status: 3 })
assert.equal(projected.isActive(), true)
assert.equal(projected.flushState(), undefined)
assert.deepEqual(called, [
  'invoke:GetCurrentProcessId',
  'invoke:QueryStatus',
  'invoke:IsActive',
  'invoke:FlushState',
])
"#,
        );
    }

    #[test]
    fn byte_counted_opaque_buffer_does_not_require_element_layout() {
        let mut function = synthetic_function("QueryOpaqueData");
        function.parameters = vec![
            RawParameter {
                name: "data".into(),
                typ: RawType {
                    base: RawBaseType::Unknown("variable native record".into()),
                    pointer_depth: 1,
                    constness: RawConstness::Mutable,
                },
                direction: RawDirection::Out,
                nullable: true,
                reserved: false,
                null_null_terminated: false,
                buffer: Some(RawBuffer {
                    element: RawType {
                        base: RawBaseType::Unknown("variable native record".into()),
                        pointer_depth: 0,
                        constness: RawConstness::Unspecified,
                    },
                    size: RawBufferSize::ByteCountParam(1),
                }),
                free_with: None,
            },
            RawParameter {
                name: "size".into(),
                typ: RawType {
                    base: RawBaseType::Scalar(RawScalar::U32),
                    pointer_depth: 1,
                    constness: RawConstness::Mutable,
                },
                direction: RawDirection::InOut,
                nullable: false,
                reserved: false,
                null_null_terminated: false,
                buffer: None,
                free_with: None,
            },
        ];
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function.clone()],
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert!(omitted.is_empty(), "{omitted:#?}");
        assert!(output.js.contains("_bufferCount(data, 1)"));
        assert!(
            output
                .js
                .contains("DynWin32.alignedDataPointer(data, 8, true)")
        );
        assert!(
            output
                .dts
                .contains("queryOpaqueData(data: Buffer | Uint8Array | null)")
        );
        assert!(output.dts.contains("readonly size: number"));

        function.parameters[0].buffer.as_mut().unwrap().size = RawBufferSize::ElementCountParam(1);
        let projection = project_apis(&RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        });
        assert_eq!(projection.complete_count(), 0);
        assert!(
            projection.omitted[0]
                .reason
                .contains("native buffer element")
        );

        function = synthetic_function("QueryDoublePointer");
        function.parameters = vec![
            RawParameter {
                name: "data".into(),
                typ: RawType {
                    base: RawBaseType::Scalar(RawScalar::U8),
                    pointer_depth: 2,
                    constness: RawConstness::Mutable,
                },
                direction: RawDirection::Out,
                nullable: true,
                reserved: false,
                null_null_terminated: false,
                buffer: Some(RawBuffer {
                    element: scalar(RawScalar::U8),
                    size: RawBufferSize::ByteCountParam(1),
                }),
                free_with: None,
            },
            RawParameter {
                name: "size".into(),
                typ: scalar(RawScalar::U32),
                direction: RawDirection::In,
                nullable: false,
                reserved: false,
                null_null_terminated: false,
                buffer: None,
                free_with: None,
            },
        ];
        let projection = project_apis(&RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions: vec![function],
            constants: Vec::new(),
        });
        assert_eq!(projection.complete_count(), 0);
        assert!(
            projection.omitted[0]
                .reason
                .contains("one data indirection")
        );
    }

    fn handle_type(namespace: &str, name: &str, cleanup: &str) -> RawType {
        RawType {
            base: RawBaseType::Named {
                namespace: namespace.into(),
                name: name.into(),
                kind: RawNamedKind::Handle {
                    cleanup: Some(cleanup.into()),
                },
            },
            pointer_depth: 0,
            constness: RawConstness::Unspecified,
        }
    }

    #[test]
    fn direct_handle_ownership_uses_exact_function_evidence() {
        let cases = [
            (
                "Windows.Win32.System.Memory",
                "LocalAlloc",
                "HLOCAL",
                "LocalFree",
                "localFree",
            ),
            (
                "Windows.Win32.System.Memory",
                "GlobalAlloc",
                "HGLOBAL",
                "GlobalFree",
                "globalFree",
            ),
            (
                "Windows.Win32.System.LibraryLoader",
                "LoadLibraryW",
                "HMODULE",
                "FreeLibrary",
                "freeLibrary",
            ),
            (
                "Windows.Win32.System.Services",
                "OpenSCManagerW",
                "SC_HANDLE",
                "CloseServiceHandle",
                "closeServiceHandle",
            ),
        ];
        let mut functions = Vec::new();
        for (namespace, name, handle, cleanup, _) in cases {
            let mut function = synthetic_function(name);
            function.namespace = namespace.into();
            function.return_type = handle_type(namespace, handle, cleanup);
            functions.push(function);
        }
        let mut unknown = synthetic_function("MysteryAlloc");
        unknown.namespace = "Windows.Win32.System.Memory".into();
        unknown.return_type = handle_type("Windows.Win32.Foundation", "HGLOBAL", "GlobalFree");
        functions.push(unknown);
        let raw = RawApis {
            namespace: "Tests".into(),
            class_name: "Apis".into(),
            functions,
            constants: Vec::new(),
        };
        let (output, omitted) = generate_apis_files(&raw, "@microsoft/dynwinrt/win32");
        assert_eq!(omitted.len(), 5, "{omitted:#?}");
        let mystery = omitted
            .iter()
            .find(|o| o.identity.ends_with("::MysteryAlloc"))
            .unwrap();
        assert_eq!(
            serde_json::to_value(mystery.code).unwrap(),
            "missing_handle_return_ownership"
        );
        assert_eq!(
            omitted
                .iter()
                .filter(|o| o.reason == "win32.missing-raw-evidence")
                .count(),
            4
        );
        assert!(!output.js.contains("returnCleanup: \"localFree\""));
        let Some(winmd) = metadata() else {
            return;
        };
        let functions = cases
            .iter()
            .map(|(namespace, name, _, _, _)| {
                crate::win32_metadata::parse_apis(&winmd, namespace, "Apis")
                    .unwrap()
                    .functions
                    .into_iter()
                    .find(|f| f.name == *name)
                    .unwrap()
            })
            .collect();
        let (output, omitted) = generate_apis_files(
            &RawApis {
                namespace: "Tests".into(),
                class_name: "Apis".into(),
                functions,
                constants: Vec::new(),
            },
            "@microsoft/dynwinrt/win32",
        );
        assert!(omitted.is_empty(), "{omitted:#?}");
        for (_, _, _, _, cleanup) in cases {
            assert!(output.js.contains(&format!("returnCleanup: \"{cleanup}\"")));
        }
        assert_eq!(output.js.matches("successRule: \"validHandle\"").count(), 4);
    }
}
