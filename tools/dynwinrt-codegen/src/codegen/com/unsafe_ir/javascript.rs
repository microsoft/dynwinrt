// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! JavaScript / TypeScript renderer for the language-neutral `unsafe_ir` plan.

use std::collections::BTreeMap;

use crate::com_metadata::ComInterfaceMeta;

use super::super::capability::{
    MetadataSetIdentity, RawClassification, classify_interface_methods,
    metadata_set_identity_for_paths, metadata_set_identity_for_session,
};
use super::super::javascript::naming::{camel_case, escape_js_binding_name};
use super::plan::{
    UnsafeAbiType, UnsafeExactInterfaceOutputCallPlan, UnsafeExecutableMethodPlan,
    UnsafeInterfacePlan, UnsafeMethodPlan, UnsafeMethodStatus, UnsafeOutputKind, UnsafeOutputPlan,
    UnsafeOutputSource, UnsafeParamDirection, UnsafeParamKind, UnsafePointerOwnershipKind,
    UnsafeReturnKind, plan_unsafe_interface_with_metadata,
};
use super::{
    Stage2Coverage, UNSAFE_SUPPORT_SCHEMA_VERSION, UnsafeExactInterfaceOutput,
    UnsafeExactInterfaceOutputCall, UnsafeGeneratedOutput, UnsafeInterfaceSupport,
    UnsafeMethodSupport, UnsafeNativeLayout, UnsafeStrategyRequirement, unsafe_module_path,
    validate_unsafe_supports,
};

pub fn measure_stage2_coverage(winmd_paths: &str) -> Result<Stage2Coverage, String> {
    let session = crate::com_metadata::ComMetadataSession::open(winmd_paths)
        .ok_or_else(|| format!("Failed to load Classic COM metadata from {winmd_paths}"))?;
    let metadata = metadata_set_identity_for_session(&session)?;
    let mut interfaces = crate::com_metadata::parse_all_com_interfaces_with_com_session(&session)
        .into_iter()
        .filter(|interface| {
            (interface.is_iunknown_rooted || interface.interface.name.ends_with("Interop"))
                && !(interface.interface.namespace == "Windows.Win32.UI.Controls.RichEdit"
                    && interface.interface.name == "ITextHost2")
        })
        .collect::<Vec<_>>();
    interfaces.sort_by(|left, right| {
        format!("{}.{}", left.interface.namespace, left.interface.name).cmp(&format!(
            "{}.{}",
            right.interface.namespace, right.interface.name
        ))
    });
    let mut coverage = Stage2Coverage {
        x64_manual_interfaces: 0,
        x64_manual_interfaces_with_executable_method: 0,
        x64_manual_interfaces_with_executable_manual_method: 0,
        executable_manual_methods: 0,
        remaining_manual_methods: 0,
        runtime_blocked_methods: 0,
    };
    for interface in &interfaces {
        if super::super::evaluate_complete_js_interface(interface, winmd_paths, &session).is_ok() {
            continue;
        }
        let methods = classify_interface_methods(interface)?;
        let x64_manual = methods.iter().all(|method| {
            method.targets["x64"].classification != RawClassification::RawRuntimeBlocked
        }) && methods.iter().any(|method| {
            method.targets["x64"].classification == RawClassification::RawManualContract
        });
        if x64_manual {
            coverage.x64_manual_interfaces += 1;
        }
        let output = generate_unsafe_interface_files_with_metadata(interface, &metadata)?;
        coverage.executable_manual_methods += output.manual_methods;
        coverage.runtime_blocked_methods += output.blocked_methods;
        if x64_manual && output.js.is_some() {
            coverage.x64_manual_interfaces_with_executable_method += 1;
        }
        if x64_manual && output.manual_methods > 0 {
            coverage.x64_manual_interfaces_with_executable_manual_method += 1;
        }
    }
    Ok(coverage)
}

pub fn generate_unsafe_interface_files(
    meta: &ComInterfaceMeta,
    winmd_paths: &str,
) -> Result<UnsafeGeneratedOutput, String> {
    let metadata = metadata_set_identity_for_paths(winmd_paths)?;
    generate_unsafe_interface_files_with_metadata(meta, &metadata)
}

pub fn generate_unsafe_interface_files_with_metadata(
    meta: &ComInterfaceMeta,
    metadata: &MetadataSetIdentity,
) -> Result<UnsafeGeneratedOutput, String> {
    let plan = plan_unsafe_interface_with_metadata(meta, metadata)?;
    render_unsafe_interface_plan(&plan)
}

pub fn render_unsafe_interface_plan(
    plan: &UnsafeInterfacePlan,
) -> Result<UnsafeGeneratedOutput, String> {
    let class_name = format!("{}Unsafe", plan.name);
    let module_path = unsafe_module_path(&plan.namespace, &class_name)?;
    let support = build_js_support(plan, &class_name, &module_path);
    if !plan.has_executable_methods() {
        return Ok(UnsafeGeneratedOutput {
            class_name,
            module_path,
            js: None,
            dts: None,
            support,
            metadata_complete_methods: plan.metadata_complete_methods,
            manual_methods: plan.manual_methods,
            blocked_methods: plan.blocked_methods,
        });
    }
    let (js, dts) = render_unsafe_class(plan, &class_name, &support)?;
    Ok(UnsafeGeneratedOutput {
        class_name,
        module_path,
        js: Some(js),
        dts: Some(dts),
        support,
        metadata_complete_methods: plan.metadata_complete_methods,
        manual_methods: plan.manual_methods,
        blocked_methods: plan.blocked_methods,
    })
}

fn build_js_support(
    plan: &UnsafeInterfacePlan,
    class_name: &str,
    module_path: &str,
) -> UnsafeInterfaceSupport {
    let methods = plan
        .methods
        .iter()
        .map(|method| {
            let strategy_requirements = method
                .executable
                .as_ref()
                .filter(|_| method.status == UnsafeMethodStatus::ManualContract)
                .map(strategy_requirements_from_executable)
                .unwrap_or_default();
            UnsafeMethodSupport {
                name: method.metadata_name.clone(),
                projected_name: camel_case(&method.projected_name),
                declaring_iid: method.declaring_iid.clone(),
                absolute_slot: method.absolute_slot,
                signature_fingerprint: method.signature_fingerprint.clone(),
                status: method.status.key().into(),
                reasons: method.reasons.clone(),
                strategy_requirements,
                exact_interface_outputs: method
                    .exact_interface_outputs
                    .iter()
                    .map(
                        |(parameter_index, parameter_name, contract)| UnsafeExactInterfaceOutput {
                            entry_id: contract.entry_id.clone(),
                            family_id: contract.family_id.clone(),
                            contract_kind: contract.contract_kind.clone(),
                            parameter_index: *parameter_index,
                            parameter_name: parameter_name.clone(),
                            interface_iid: contract.interface_iid.clone(),
                            argument_optional: contract.argument_optional,
                            nullable_on_success: contract.nullable_on_success,
                            reason: contract.reason.clone(),
                            citation: contract.citation.clone(),
                        },
                    )
                    .collect(),
                exact_interface_output_call: method.exact_interface_output_call.as_ref().map(
                    |contract| UnsafeExactInterfaceOutputCall {
                        entry_id: contract.entry_id.clone(),
                        family_id: contract.family_id.clone(),
                        contract_kind: contract.contract_kind.clone(),
                        source_fingerprint: contract.source_fingerprint.clone(),
                        flags_param_index: contract.flags_param_index,
                        context_param_index: contract.context_param_index,
                        synchronous_output_param_index: contract.synchronous_output_param_index,
                        semisynchronous_output_param_index: contract
                            .semisynchronous_output_param_index,
                        synchronous_flags: contract.synchronous_flags,
                        semisynchronous_flag_value: contract.semisynchronous_flag_value,
                        flags_option_name: contract.flags_option_name.clone(),
                        synchronous_output_option_name: contract
                            .synchronous_output_option_name
                            .clone(),
                        semisynchronous_output_option_name: contract
                            .semisynchronous_output_option_name
                            .clone(),
                        reason: contract.reason.clone(),
                        citation: contract.citation.clone(),
                    },
                ),
                targets: method.targets.clone(),
            }
        })
        .collect();
    UnsafeInterfaceSupport {
        schema_version: UNSAFE_SUPPORT_SCHEMA_VERSION,
        metadata: plan.metadata.clone(),
        interface_name: plan.qualified_name.clone(),
        interface_iid: plan.iid.clone(),
        root: plan.root.key().into(),
        base_iids: plan.base_iids.clone(),
        unsafe_class: class_name.into(),
        module_path: module_path.into(),
        methods,
    }
}

pub const JS_IMPLEMENTED_POINTER_MODES: &[&str] = &[
    "raw",
    "unclassified",
    "borrowed",
    "coTaskMem",
    "bstr",
    "localAlloc",
    "globalAlloc",
    "safeArray",
    "com",
];

pub const JS_IMPLEMENTED_HANDLE_MODES: &[&str] = &[
    "borrowed",
    "raw",
    "closeHandle",
    "destroyIcon",
    "deleteObject",
];

fn js_allowed_output_modes(output: &UnsafeOutputPlan) -> Vec<String> {
    match &output.kind {
        UnsafeOutputKind::Pointer {
            allowed_ownerships,
            is_safe_array,
            ..
        } => {
            let mut modes = allowed_ownerships
                .iter()
                .map(|kind| kind.key())
                .filter(|mode| JS_IMPLEMENTED_POINTER_MODES.contains(mode))
                .map(str::to_string)
                .collect::<Vec<_>>();
            // JS v1 `UnsafePointerOutput.unclassified()` is accepted only on
            // general untyped parameter outputs where every ownership mode is open,
            // never on SAFEARRAY**, string pointers, BSTR, or direct returns.
            if matches!(output.source, UnsafeOutputSource::Param { .. })
                && !is_safe_array
                && allowed_ownerships.len() == UnsafePointerOwnershipKind::ALL.len()
            {
                modes.push("unclassified".into());
            }
            modes
        }
        UnsafeOutputKind::Handle {
            allowed_cleanups, ..
        } => allowed_cleanups
            .iter()
            .map(|kind| kind.key())
            .filter(|mode| JS_IMPLEMENTED_HANDLE_MODES.contains(mode))
            .map(str::to_string)
            .collect(),
    }
}

fn strategy_requirements_from_executable(
    exec: &UnsafeExecutableMethodPlan,
) -> Vec<UnsafeStrategyRequirement> {
    let mut requirements = Vec::new();
    for param in &exec.params {
        match &param.kind {
            UnsafeParamKind::DirectValue
            | UnsafeParamKind::WritableStorage { .. }
            | UnsafeParamKind::ExactInterfaceOutput(_) => {}
            UnsafeParamKind::Pointee(pointee) => {
                requirements.push(UnsafeStrategyRequirement {
                    source: Some("parameter".into()),
                    parameter_index: Some(param.index),
                    parameter_name: Some(param.name.clone()),
                    strategy: "UnsafePointee".into(),
                    reasons: pointee.reasons.clone(),
                    direction: Some(pointee.direction.key().into()),
                    nullable: Some(pointee.nullable),
                    pointee_layouts: Some(pointee.layouts.clone()),
                    allowed_modes: None,
                });
            }
            UnsafeParamKind::Buffer(buffer) => {
                requirements.push(UnsafeStrategyRequirement {
                    source: Some("parameter".into()),
                    parameter_index: Some(param.index),
                    parameter_name: Some(param.name.clone()),
                    strategy: "UnsafeCountedBuffer".into(),
                    reasons: buffer.reasons.clone(),
                    direction: Some(buffer.direction.key().into()),
                    nullable: Some(buffer.nullable),
                    pointee_layouts: None,
                    allowed_modes: None,
                });
            }
            UnsafeParamKind::Output { output_index } => {
                let output = &exec.outputs[*output_index];
                let strategy = match &output.kind {
                    UnsafeOutputKind::Pointer { .. } => "UnsafePointerOutput",
                    UnsafeOutputKind::Handle { .. } => "UnsafeHandleOutput",
                };
                requirements.push(UnsafeStrategyRequirement {
                    source: Some("parameter".into()),
                    parameter_index: Some(param.index),
                    parameter_name: Some(param.name.clone()),
                    strategy: strategy.into(),
                    reasons: output.reasons.clone(),
                    direction: Some(param.direction.key().into()),
                    nullable: Some(param.optional),
                    pointee_layouts: None,
                    allowed_modes: Some(js_allowed_output_modes(output)),
                });
            }
            UnsafeParamKind::Replacement(replacement) => {
                requirements.push(UnsafeStrategyRequirement {
                    source: Some("parameter".into()),
                    parameter_index: Some(param.index),
                    parameter_name: Some(param.name.clone()),
                    strategy: "UnsafeInterfaceReplacement".into(),
                    reasons: replacement.reasons.clone(),
                    direction: Some(UnsafeParamDirection::InOut.key().into()),
                    nullable: Some(replacement.nullable),
                    pointee_layouts: None,
                    allowed_modes: None,
                });
            }
            UnsafeParamKind::RawFallback { reasons } => {
                requirements.push(UnsafeStrategyRequirement {
                    source: Some("parameter".into()),
                    parameter_index: Some(param.index),
                    parameter_name: Some(param.name.clone()),
                    strategy: "UnsafeRawCall".into(),
                    reasons: reasons.clone(),
                    direction: Some(param.direction.key().into()),
                    nullable: Some(param.optional),
                    pointee_layouts: None,
                    allowed_modes: None,
                });
            }
        }
    }
    if let Some(output_index) = exec.direct_return_output {
        let output = &exec.outputs[output_index];
        let (strategy, pointee_layouts) = match &output.kind {
            UnsafeOutputKind::Pointer {
                pointee_layouts, ..
            } => ("UnsafePointerOutput", pointee_layouts.clone()),
            UnsafeOutputKind::Handle { .. } => ("UnsafeHandleOutput", None),
        };
        requirements.push(UnsafeStrategyRequirement {
            source: Some("return".into()),
            parameter_index: None,
            parameter_name: None,
            strategy: strategy.into(),
            reasons: output.reasons.clone(),
            direction: Some("return".into()),
            nullable: None,
            pointee_layouts,
            allowed_modes: Some(js_allowed_output_modes(output)),
        });
    }
    if !exec.raw_fallback_reasons.is_empty() {
        requirements.push(UnsafeStrategyRequirement {
            source: None,
            parameter_index: None,
            parameter_name: None,
            strategy: "UnsafeRawCall".into(),
            reasons: exec.raw_fallback_reasons.clone(),
            direction: None,
            nullable: None,
            pointee_layouts: None,
            allowed_modes: None,
        });
    }
    requirements
}

struct LayoutRegistry {
    entries: BTreeMap<String, (String, bool, String)>,
}

impl LayoutRegistry {
    fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    fn register(
        &mut self,
        namespace: &str,
        name: &str,
        is_union: bool,
        descriptor: &str,
    ) -> String {
        let key = format!("{namespace}.{name}");
        if let Some((variable, _, _)) = self.entries.get(&key) {
            return variable.clone();
        }
        let variable = format!("_layout{}", self.entries.len());
        self.entries
            .insert(key, (variable.clone(), is_union, descriptor.to_string()));
        variable
    }
}

struct RenderedMethod {
    registration: String,
    js: String,
    dts: String,
}

fn render_unsafe_class(
    plan: &UnsafeInterfacePlan,
    class_name: &str,
    support: &UnsafeInterfaceSupport,
) -> Result<(String, String), String> {
    let raw_runtime_import = serde_json::to_string(
        &super::super::javascript::render::com_raw_runtime_import_name_for_depth(
            super::super::javascript::layout::canonical_namespace_depth(&plan.namespace) + 1,
        ),
    )
    .map_err(|error| error.to_string())?;
    let executable = plan
        .methods
        .iter()
        .filter_map(|method| method.executable.as_ref().map(|exec| (method, exec)))
        .collect::<Vec<_>>();
    let mut layouts = LayoutRegistry::new();
    let has_manual = executable
        .iter()
        .any(|(method, _)| method.status == UnsafeMethodStatus::ManualContract);
    let uses_strategy_runtime = has_manual
        || executable.iter().any(|(method, _)| {
            method.exact_interface_output_call.is_some()
                || !method.exact_interface_outputs.is_empty()
        });
    let runtime_path = format!(
        "{}runtime.js",
        "../".repeat(plan.namespace.split('.').count())
    );
    let rendered = executable
        .iter()
        .map(|(method, exec)| render_method(method, exec, &mut layouts))
        .collect::<Result<Vec<_>, _>>()?;
    let mut js = String::new();
    js.push_str("// Generated by dynwinrt-codegen — do not edit\n'use strict';\n");
    js.push_str(&format!("const {{ DynCom, DynComMethodSig, DynComUnsafe, DynComRaw, DynComRawMemory, DynComRawOwnedComPointer, DynComRawPointer, DynComRawStructLayout, DynComRawUnionLayout, WinGuid }} = require({raw_runtime_import});\n\n"));
    if uses_strategy_runtime {
        js.push_str(&format!(
            "const {{ __prepareStrategy, __prepareDirectOutput, __prepareWritableStorage, __prepareExactWritableSpan, __strategyArgument, __assertRawContract, __validateStrategySpans, __activateStrategies, __markDispatchEntered, __finishStrategy, __finishDirectOutput, __failStrategy, __releaseExtracted, __attachUnsafeOutputs }} = require('{}');\n\n",
            runtime_path
        ));
    }
    js.push_str(&format!("const IID = WinGuid.parse('{}');\n", plan.iid));
    for (variable, is_union, descriptor) in layouts.entries.values() {
        js.push_str(&format!(
            "const {variable} = {}.fromDescriptor({});\n",
            if *is_union {
                "DynComRawUnionLayout"
            } else {
                "DynComRawStructLayout"
            },
            serde_json::to_string(descriptor).map_err(|error| error.to_string())?
        ));
    }
    js.push_str(&format!(
        "const _support = Object.freeze({});\n",
        serde_json::to_string(support).map_err(|error| error.to_string())?
    ));
    js.push_str(&format!(
        "const _interface = DynComUnsafe.{}('{}', IID)\n",
        if plan.is_iunknown_rooted {
            "registerIUnknownInterface"
        } else {
            "registerIInspectableInterface"
        },
        plan.qualified_name
    ));
    for method in &rendered {
        js.push_str(&method.registration);
    }
    js.push_str(";\nconst _token = Symbol('generated unsafe COM wrapper');\n");
    js.push_str("function _rawPointer(value, name) {\n    if (value instanceof DynComRawMemory) return value.pointer().toValue();\n    if (value instanceof DynComRawPointer) return value.toValue();\n    throw new TypeError(`${name} must be DynComRawMemory or DynComRawPointer`);\n}\n\n");
    js.push_str("function _prepareOwnedInterfaceOutput(value, name, optional) {\n    if (value === null && optional) return DynComRawPointer.null().toValue();\n    if (!(value instanceof DynComRawMemory)) throw new TypeError(`${name} must be empty DynComRawMemory${optional ? ' or null' : ''}`);\n    if (value.released) throw new Error(`${name} output slot has been released`);\n    const width = BigInt(DynComRaw.pointerSize());\n    if (value.size < width) throw new RangeError(`${name} output slot is smaller than pointer width`);\n    const pointer = value.pointer();\n    if (value.alignment < width || pointer.address % width !== 0n) throw new RangeError(`${name} output slot is not pointer-aligned`);\n    if (!value.readPointer(0).isNull) throw new Error(`${name} output slot must start null`);\n    return pointer.toValue();\n}\n\n");
    js.push_str("function _takeOwnedInterfaceOutput(value, name, iid, nullable) {\n    if (value === null) return null;\n    const pointer = value.readPointer(0);\n    if (pointer.isNull) {\n        if (nullable) return null;\n        throw new Error(`${name} required interface output was null`);\n    }\n    value.writePointer(0, DynComRawPointer.null());\n    return DynComRawOwnedComPointer.assumeTransferred(pointer, iid);\n}\n\n");
    js.push_str("function _cleanupOwnedInterfaceOutput(value) {\n    if (value === null) return;\n    const pointer = value.readPointer(0);\n    if (pointer.isNull) return;\n    value.writePointer(0, DynComRawPointer.null());\n    DynComRawOwnedComPointer.assumeTransferred(pointer).release();\n}\n\n");
    js.push_str(&format!("class {class_name} {{\n"));
    js.push_str("    constructor(token, obj) {\n        if (token !== _token) throw new TypeError('Use the static from() factory');\n        this._obj = obj;\n    }\n");
    js.push_str("    static from(value) {\n        const native = value && value.nativeValue ? value.nativeValue : value;\n        const cast = native.cast(IID);\n        DynCom.bindComObject(cast);\n        return new this(_token, cast);\n    }\n");
    js.push_str("    static iid = IID;\n    static support = _support;\n");
    js.push_str("    get nativeValue() { return this._obj; }\n");
    js.push_str("    release() { this._obj.release(); }\n");
    for method in &rendered {
        js.push_str(&method.js);
    }
    js.push_str("}\n");
    js.push_str(&format!("exports.{class_name} = {class_name};\n"));

    let mut dts = String::new();
    dts.push_str("// Generated by dynwinrt-codegen — do not edit\n");
    dts.push_str(&format!("import type {{ DynComRawMemory, DynComRawOwnedComPointer, DynComRawPointer, DynWinRtValue, WinGuid }} from {raw_runtime_import};\n\n"));
    if has_manual {
        dts.push_str(&format!(
            "import type {{ UnsafePointee, UnsafePointerOutput, UnsafeHandleOutput, UnsafeInterfaceReplacement, UnsafeInterfaceReplacementResult, UnsafeCountedBuffer, UnsafeRawCall }} from '{}';\n\n",
            runtime_path
        ));
    }
    dts.push_str("export type UnsafeMethodStatus = 'raw_metadata_complete' | 'raw_manual_contract' | 'raw_runtime_blocked';\n");
    dts.push_str("export type UnsafeCleanupAvailability = 'none_required' | 'standard_supported' | 'known_external' | 'unknown';\n");
    dts.push_str("export interface UnsafeMethodLifecycle { readonly cleanup: UnsafeCleanupAvailability; readonly requires_external_pointer_or_callback: boolean; readonly requires_external_acquisition: boolean; readonly requires_current_apartment: boolean; }\n");
    dts.push_str("export interface UnsafeMethodTargetSupport { readonly classification: UnsafeMethodStatus; readonly first_blocker_reason: string | null; readonly blocker_reasons: readonly string[]; readonly manual_contract_reasons: readonly string[]; readonly lifecycle: UnsafeMethodLifecycle; }\n");
    dts.push_str("export interface UnsafeNativeLayoutRequirement { readonly size: number; readonly alignment: number; }\n");
    dts.push_str("export interface UnsafeStrategyRequirement { readonly source?: 'parameter' | 'return'; readonly parameterIndex: number | null; readonly parameterName: string | null; readonly strategy: 'UnsafePointee' | 'UnsafePointerOutput' | 'UnsafeHandleOutput' | 'UnsafeInterfaceReplacement' | 'UnsafeCountedBuffer' | 'UnsafeRawCall'; readonly reasons: readonly string[]; readonly direction: 'in' | 'out' | 'inout' | 'return' | null; readonly nullable: boolean | null; readonly pointeeLayouts: Readonly<Record<'x64' | 'i686' | 'arm64', UnsafeNativeLayoutRequirement | null>> | null; readonly allowedModes?: readonly string[]; }\n");
    dts.push_str("export interface UnsafeExactInterfaceOutput { readonly entryId: string; readonly familyId: string; readonly contractKind: string; readonly parameterIndex: number; readonly parameterName: string; readonly interfaceIid: string; readonly argumentOptional: boolean; readonly nullableOnSuccess: boolean; readonly reason: string; readonly citation: string; }\n");
    dts.push_str("export interface UnsafeExactInterfaceOutputCall { readonly entryId: string; readonly familyId: string; readonly contractKind: string; readonly sourceFingerprint: string; readonly flagsParamIndex: number; readonly contextParamIndex: number; readonly synchronousOutputParamIndex: number | null; readonly semisynchronousOutputParamIndex: number | null; readonly synchronousFlags: number; readonly semisynchronousFlagValue: number; readonly flagsOptionName: string; readonly synchronousOutputOptionName: string | null; readonly semisynchronousOutputOptionName: string | null; readonly reason: string; readonly citation: string; }\n");
    dts.push_str("export interface UnsafeMethodSupport { readonly name: string; readonly projectedName: string; readonly declaringIid: string; readonly absoluteSlot: number; readonly signatureFingerprint: string; readonly status: UnsafeMethodStatus; readonly reasons: readonly string[]; readonly strategyRequirements: readonly UnsafeStrategyRequirement[]; readonly exactInterfaceOutputs: readonly UnsafeExactInterfaceOutput[]; readonly exactInterfaceOutputCall: UnsafeExactInterfaceOutputCall | null; readonly targets: Readonly<Record<'x64' | 'i686' | 'arm64', UnsafeMethodTargetSupport>>; }\n");
    dts.push_str("export interface UnsafeMetadataFile { readonly file: string; readonly package: string; readonly version: string; readonly sha256: string; }\n");
    dts.push_str("export interface UnsafeMetadataSupport { readonly setSha256: string; readonly files: readonly UnsafeMetadataFile[]; readonly definingFile: UnsafeMetadataFile | null; }\n");
    dts.push_str(&format!("export interface UnsafeInterfaceSupport {{ readonly schemaVersion: {UNSAFE_SUPPORT_SCHEMA_VERSION}; readonly metadata: UnsafeMetadataSupport; readonly interfaceName: string; readonly interfaceIid: string; readonly root: 'IUnknown' | 'IInspectable' | 'Unknown'; readonly baseIids: readonly string[]; readonly unsafeClass: string; readonly modulePath: string; readonly methods: readonly UnsafeMethodSupport[]; }}\n\n"));
    dts.push_str(&format!("export declare class {class_name} {{\n"));
    dts.push_str("    private constructor();\n");
    dts.push_str(&format!(
        "    static from(value: DynWinRtValue | {{ readonly nativeValue: DynWinRtValue }}): {class_name};\n"
    ));
    dts.push_str(
        "    static readonly iid: WinGuid;\n    static readonly support: UnsafeInterfaceSupport;\n",
    );
    dts.push_str("    readonly nativeValue: DynWinRtValue;\n    release(): void;\n");
    for method in &rendered {
        dts.push_str(&method.dts);
    }
    dts.push_str("}\n");
    Ok((js, dts))
}

fn render_method(
    method: &UnsafeMethodPlan,
    exec: &UnsafeExecutableMethodPlan,
    layouts: &mut LayoutRegistry,
) -> Result<RenderedMethod, String> {
    let mut signature = "new DynComMethodSig()".to_string();
    let mut js_args = Vec::new();
    let mut dts_args = Vec::new();
    let mut exact_interface_outputs = Vec::new();
    for param in &exec.params {
        let typ = render_abi_type(&param.abi_type, layouts)?;
        let exact_null_context = exec
            .exact_interface_output_call
            .as_ref()
            .is_some_and(|contract| contract.context_param_index == param.index);
        signature.push_str(&format!(
            ".{}({})",
            if param.optional || exact_null_context {
                "addNullableIn"
            } else {
                "addIn"
            },
            if exact_null_context {
                "DynCom.pointerType()"
            } else {
                typ.runtime_type.as_str()
            }
        ));
        if let UnsafeParamKind::ExactInterfaceOutput(contract) = &param.kind {
            exact_interface_outputs.push((param.index, param, contract));
            js_args.push(format!(
                "_prepareOwnedInterfaceOutput({}, '{}', {})",
                safe_identifier(&param.name),
                param.name,
                contract.argument_optional
            ));
            dts_args.push(format!(
                "{}: DynComRawMemory{}",
                safe_identifier(&param.name),
                if contract.argument_optional {
                    " | null"
                } else {
                    ""
                }
            ));
        } else {
            js_args.push(render_argument(&param.name, &param.abi_type));
            dts_args.push(format!(
                "{}: {}",
                safe_identifier(&param.name),
                typ.dts_input
            ));
        }
    }
    match &exec.return_kind {
        UnsafeReturnKind::HResult { semantic } => {
            if *semantic {
                signature.push_str(".preserveHresult()");
            }
        }
        UnsafeReturnKind::Void => signature.push_str(".returnsVoid()"),
        UnsafeReturnKind::Value(abi_type) => {
            let typ = render_abi_type(abi_type, layouts)?;
            signature.push_str(&format!(".returns({})", typ.runtime_type));
        }
    }
    let registration = format!(
        "    .addMethodAt({}, '{}', {})\n",
        method.absolute_slot,
        camel_case(&method.projected_name),
        signature
    );
    if method.status == UnsafeMethodStatus::ManualContract {
        return render_manual_method(method, exec, layouts, registration);
    }
    let name = safe_method_identifier(&camel_case(&method.projected_name));
    let args = exec
        .params
        .iter()
        .map(|param| safe_identifier(&param.name))
        .collect::<Vec<_>>()
        .join(", ");
    if let Some(contract) = &exec.exact_interface_output_call {
        return render_exact_interface_output_call_method(
            method,
            exec,
            contract,
            layouts,
            registration,
        );
    }
    let reserved = if exact_interface_outputs.is_empty() {
        vec!["_out".to_string()]
    } else {
        [
            "_nativeArgs",
            "_owners",
            "_error",
            "_cleanupErrors",
            "_cleanup",
            "_index",
            "_prepareOwnedInterfaceOutput",
            "_takeOwnedInterfaceOutput",
            "_cleanupOwnedInterfaceOutput",
            "WinGuid",
            "Object",
            "AggregateError",
        ]
        .into_iter()
        .map(str::to_string)
        .chain(
            exact_interface_outputs
                .iter()
                .map(|(index, _, _)| format!("_ownedOutput{index}")),
        )
        .collect()
    };
    validate_parameter_identifiers(method, exec, 0..exec.params.len(), reserved)?;
    if !exact_interface_outputs.is_empty() {
        let mut js = format!(
            "    /** @unsafe Exact owned COM output slots; each requested slot must start null. */\n    {name}({args}) {{\n        const _nativeArgs = [{}];\n        const _owners = [];\n        try {{\n            _interface.method({}).invokeAll(this._obj, _nativeArgs);\n",
            js_args.join(", "),
            method.absolute_slot,
        );
        let mut result_names = Vec::new();
        let mut result_types = Vec::new();
        for (index, param, contract) in &exact_interface_outputs {
            let result = format!("_ownedOutput{index}");
            js.push_str(&format!(
                "            const {result} = _takeOwnedInterfaceOutput({}, '{}', WinGuid.parse({}), {});\n            if ({result}) _owners.push({result});\n",
                safe_identifier(&param.name),
                param.name,
                serde_json::to_string(&contract.interface_iid)
                    .map_err(|error| error.to_string())?,
                contract.nullable_on_success,
            ));
            result_names.push(result);
            result_types.push(format!(
                "DynComRawOwnedComPointer{}",
                if contract.nullable_on_success || contract.argument_optional {
                    " | null"
                } else {
                    ""
                }
            ));
        }
        match result_names.as_slice() {
            [result] => js.push_str(&format!("            return {result};\n")),
            results => js.push_str(&format!(
                "            return Object.freeze([{}]);\n",
                results.join(", ")
            )),
        }
        js.push_str("        } catch (_error) {\n            const _cleanupErrors = [];\n");
        for (_, param, _) in exact_interface_outputs.iter().rev() {
            js.push_str(&format!(
                "            try {{ _cleanupOwnedInterfaceOutput({}); }} catch (_cleanup) {{ _cleanupErrors.push(_cleanup); }}\n",
                safe_identifier(&param.name)
            ));
        }
        js.push_str("            for (let _index = _owners.length - 1; _index >= 0; _index--) {\n                try { _owners[_index].release(); } catch (_cleanup) { _cleanupErrors.push(_cleanup); }\n            }\n            if (_cleanupErrors.length) throw new AggregateError([_error, ..._cleanupErrors], 'Exact interface output cleanup failed', { cause: _error });\n            throw _error;\n        }\n    }\n");
        let dts_return = match result_types.as_slice() {
            [result] => result.clone(),
            results => format!("readonly [{}]", results.join(", ")),
        };
        let dts = format!(
            "    /** @unsafe Exact owned COM output slots; each requested slot must start null. */\n    {name}({}): {dts_return};\n",
            dts_args.join(", ")
        );
        return Ok(RenderedMethod {
            registration,
            js,
            dts,
        });
    }
    let mut js =
        format!("    /** @unsafe Metadata-complete outbound ABI. */\n    {name}({args}) {{\n");
    js.push_str(&format!(
        "        const _out = _interface.method({}).invokeAll(this._obj, [{}]);\n",
        method.absolute_slot,
        js_args.join(", ")
    ));
    let (dts_return, return_expr) = render_return_value(&exec.return_kind, "_out[0]", layouts)?;
    if let Some(conversion) = return_expr {
        js.push_str(&format!("        return {conversion};\n"));
    }
    js.push_str("    }\n");
    let dts = format!(
        "    /** @unsafe Metadata-complete outbound ABI. */\n    {name}({}): {dts_return};\n",
        dts_args.join(", ")
    );
    Ok(RenderedMethod {
        registration,
        js,
        dts,
    })
}

fn render_exact_interface_output_call_method(
    method: &UnsafeMethodPlan,
    exec: &UnsafeExecutableMethodPlan,
    contract: &UnsafeExactInterfaceOutputCallPlan,
    layouts: &mut LayoutRegistry,
    registration: String,
) -> Result<RenderedMethod, String> {
    let (
        Some(synchronous_output_param_index),
        Some(semisynchronous_output_param_index),
        Some(synchronous_output_option_name),
        Some(semisynchronous_output_option_name),
    ) = (
        contract.synchronous_output_param_index,
        contract.semisynchronous_output_param_index,
        contract.synchronous_output_option_name.as_deref(),
        contract.semisynchronous_output_option_name.as_deref(),
    )
    else {
        return Err("Generated unsafe exact-output emitter requires outputs in both modes".into());
    };
    let flags = exec
        .params
        .get(contract.flags_param_index)
        .ok_or_else(|| "Exact interface output flags parameter is out of range".to_string())?;
    let context = exec
        .params
        .get(contract.context_param_index)
        .ok_or_else(|| "Exact interface output context parameter is out of range".to_string())?;
    let synchronous = exec
        .params
        .get(synchronous_output_param_index)
        .ok_or_else(|| "Exact synchronous output parameter is out of range".to_string())?;
    let semisynchronous = exec
        .params
        .get(semisynchronous_output_param_index)
        .ok_or_else(|| "Exact semisynchronous output parameter is out of range".to_string())?;
    let UnsafeParamKind::ExactInterfaceOutput(synchronous_contract) = &synchronous.kind else {
        return Err("Exact synchronous output has no ownership contract".into());
    };
    let UnsafeParamKind::ExactInterfaceOutput(semisynchronous_contract) = &semisynchronous.kind
    else {
        return Err("Exact semisynchronous output has no ownership contract".into());
    };
    if !synchronous_contract.argument_optional
        || !semisynchronous_contract.argument_optional
        || synchronous_contract.nullable_on_success
        || semisynchronous_contract.nullable_on_success
    {
        return Err("Exact mode-selected interface outputs must be optional arguments with non-null requested results".into());
    }

    let mut public_args = Vec::new();
    let mut dts_args = Vec::new();
    let mut native_args = Vec::new();
    for param in &exec.params {
        if contract.public_input_param_indices.contains(&param.index) {
            let rendered = render_abi_type(&param.abi_type, layouts)?;
            let name = safe_identifier(&param.name);
            public_args.push(name.clone());
            dts_args.push(format!("{name}: {}", rendered.dts_input));
            native_args.push(render_argument(&param.name, &param.abi_type));
        } else if param.index == contract.flags_param_index {
            native_args.push(render_argument(
                &contract.flags_option_name,
                &param.abi_type,
            ));
        } else if param.index == contract.context_param_index {
            native_args.push("DynComRawPointer.null().toValue()".into());
        } else if param.index == synchronous_output_param_index {
            native_args.push("__strategyArgument(_synchronousOutputRecord)".into());
        } else if param.index == semisynchronous_output_param_index {
            native_args.push("__strategyArgument(_semisynchronousOutputRecord)".into());
        } else {
            return Err(format!(
                "Exact interface output call does not describe parameter {} ({})",
                param.index, param.name
            ));
        }
    }
    if flags.direction != UnsafeParamDirection::In || context.direction != UnsafeParamDirection::In
    {
        return Err("Exact interface output flags and context must be input parameters".into());
    }

    let name = safe_method_identifier(&camel_case(&method.projected_name));
    let flags_name = safe_identifier(&contract.flags_option_name);
    let synchronous_name = safe_identifier(synchronous_output_option_name);
    let semisynchronous_name = safe_identifier(semisynchronous_output_option_name);
    validate_parameter_identifiers(
        method,
        exec,
        contract.public_input_param_indices.iter().copied(),
        [
            "options",
            "Object",
            "TypeError",
            "undefined",
            "Number",
            "RangeError",
            "AggregateError",
            "WinGuid",
            "_isSynchronous",
            "_isSemisynchronous",
            "_synchronousOutputRecord",
            "_semisynchronousOutputRecord",
            "_prepared",
            "_nativeArgs",
            "_owners",
            "_owner",
            "_error",
            "_cleanupErrors",
            "_cleanup",
            "_index",
            "__prepareExactWritableSpan",
            "__validateStrategySpans",
            "__strategyArgument",
            "_takeOwnedInterfaceOutput",
            "_cleanupOwnedInterfaceOutput",
        ]
        .into_iter()
        .map(str::to_string)
        .chain([
            flags_name.clone(),
            synchronous_name.clone(),
            semisynchronous_name.clone(),
        ]),
    )?;
    let method_args = if public_args.is_empty() {
        "options".into()
    } else {
        format!("{}, options", public_args.join(", "))
    };
    let js = format!(
        "    /** @unsafe Exact OpenNamespace mode contract; pCtx is always native null. */\n    {name}({method_args}) {{\n        if (!options || Object.getPrototypeOf(options) !== Object.prototype) throw new TypeError('options must be a plain object');\n        if (options.pCtx !== undefined && options.pCtx !== null) throw new TypeError('pCtx is reserved and must be native null');\n        const {flags_name} = options[{}];\n        if (!Number.isInteger({flags_name}) || {flags_name} < -2147483648 || {flags_name} > 2147483647) throw new RangeError('{} must be an exact signed 32-bit integer');\n        const {synchronous_name} = options[{}] ?? null;\n        const {semisynchronous_name} = options[{}] ?? null;\n        if (({synchronous_name} === null) === ({semisynchronous_name} === null)) throw new TypeError('Exactly one OpenNamespace output must be supplied');\n        const _isSynchronous = {flags_name} === {};\n        const _isSemisynchronous = {flags_name} === {};\n        if ({synchronous_name} !== null && !_isSynchronous) throw new TypeError('workingNamespace requires synchronous lFlags');\n        if ({semisynchronous_name} !== null && !_isSemisynchronous) throw new TypeError('result requires exact WBEM_FLAG_RETURN_IMMEDIATELY lFlags');\n        const _synchronousOutputRecord = __prepareExactWritableSpan({synchronous_name}, '{}', true);\n        const _semisynchronousOutputRecord = __prepareExactWritableSpan({semisynchronous_name}, '{}', true);\n        const _prepared = [_synchronousOutputRecord, _semisynchronousOutputRecord];\n        __validateStrategySpans(_prepared);\n        const _nativeArgs = [{}];\n        const _owners = [];\n        try {{\n            _interface.method({}).invokeAll(this._obj, _nativeArgs);\n            const _owner = {synchronous_name} !== null\n                ? _takeOwnedInterfaceOutput({synchronous_name}, '{}', WinGuid.parse({}), false)\n                : _takeOwnedInterfaceOutput({semisynchronous_name}, '{}', WinGuid.parse({}), false);\n            _owners.push(_owner);\n            return _owner;\n        }} catch (_error) {{\n            const _cleanupErrors = [];\n            try {{ _cleanupOwnedInterfaceOutput({semisynchronous_name}); }} catch (_cleanup) {{ _cleanupErrors.push(_cleanup); }}\n            try {{ _cleanupOwnedInterfaceOutput({synchronous_name}); }} catch (_cleanup) {{ _cleanupErrors.push(_cleanup); }}\n            for (let _index = _owners.length - 1; _index >= 0; _index--) {{\n                try {{ _owners[_index].release(); }} catch (_cleanup) {{ _cleanupErrors.push(_cleanup); }}\n            }}\n            if (_cleanupErrors.length) throw new AggregateError([_error, ..._cleanupErrors], 'Exact interface output cleanup failed', {{ cause: _error }});\n            throw _error;\n        }}\n    }}\n",
        serde_json::to_string(&contract.flags_option_name).map_err(|error| error.to_string())?,
        contract.flags_option_name,
        serde_json::to_string(synchronous_output_option_name).map_err(|error| error.to_string())?,
        serde_json::to_string(semisynchronous_output_option_name)
            .map_err(|error| error.to_string())?,
        contract.synchronous_flags,
        contract.semisynchronous_flag_value,
        synchronous.name,
        semisynchronous.name,
        native_args.join(", "),
        method.absolute_slot,
        synchronous.name,
        serde_json::to_string(&synchronous_contract.interface_iid)
            .map_err(|error| error.to_string())?,
        semisynchronous.name,
        serde_json::to_string(&semisynchronous_contract.interface_iid)
            .map_err(|error| error.to_string())?,
    );
    let public_dts = if dts_args.is_empty() {
        String::new()
    } else {
        format!("{}, ", dts_args.join(", "))
    };
    let dts = format!(
        "    /** @unsafe Synchronous mode; lFlags must be exactly {} and pCtx is always native null. */\n    {name}({public_dts}options: {{ readonly {}: {}; readonly {}: DynComRawMemory; readonly {}?: null }}): DynComRawOwnedComPointer;\n    /** @unsafe Semisynchronous mode; lFlags must equal WBEM_FLAG_RETURN_IMMEDIATELY ({}), and pCtx is always native null. */\n    {name}({public_dts}options: {{ readonly {}: {}; readonly {}?: null; readonly {}: DynComRawMemory }}): DynComRawOwnedComPointer;\n",
        contract.synchronous_flags,
        contract.flags_option_name,
        contract.synchronous_flags,
        synchronous_output_option_name,
        semisynchronous_output_option_name,
        contract.semisynchronous_flag_value,
        contract.flags_option_name,
        contract.semisynchronous_flag_value,
        synchronous_output_option_name,
        semisynchronous_output_option_name,
    );
    Ok(RenderedMethod {
        registration,
        js,
        dts,
    })
}

fn render_manual_method(
    method: &UnsafeMethodPlan,
    exec: &UnsafeExecutableMethodPlan,
    layouts: &mut LayoutRegistry,
    registration: String,
) -> Result<RenderedMethod, String> {
    let requirements = strategy_requirements_from_executable(exec);
    let mut public_args = Vec::new();
    let mut dts_args = Vec::new();
    let mut native_args = Vec::new();
    let mut preparation = String::new();
    let mut result_strategies = Vec::<(String, String)>::new();
    let mut generic_types = Vec::new();
    let mut record_names = Vec::new();

    for param in &exec.params {
        let name = safe_identifier(&param.name);
        public_args.push(name.clone());
        let index = param.index;
        match &param.kind {
            UnsafeParamKind::Pointee(pointee) => {
                dts_args.push(format!("{name}: UnsafePointee"));
                let contract = serialize_pointee_contract(
                    pointee.direction,
                    pointee.nullable,
                    &pointee.layouts,
                )?;
                preparation.push_str(&format!(
                    "            _manualRecord{index} = __prepareStrategy({name}, 'UnsafePointee', '{}', {contract});\n            _prepared.push(_manualRecord{index});\n",
                    param.name
                ));
                record_names.push(format!("_manualRecord{index}"));
                native_args.push(format!("__strategyArgument(_manualRecord{index})"));
            }
            UnsafeParamKind::Buffer(buffer) => {
                dts_args.push(format!("{name}: UnsafeCountedBuffer"));
                let contract = serialize_non_pointee_contract(buffer.direction, buffer.nullable)?;
                preparation.push_str(&format!(
                    "            _manualRecord{index} = __prepareStrategy({name}, 'UnsafeCountedBuffer', '{}', {contract});\n            _prepared.push(_manualRecord{index});\n",
                    param.name
                ));
                record_names.push(format!("_manualRecord{index}"));
                native_args.push(format!("__strategyArgument(_manualRecord{index})"));
            }
            UnsafeParamKind::Output { output_index } => {
                let output = &exec.outputs[*output_index];
                let strategy = match &output.kind {
                    UnsafeOutputKind::Pointer { .. } => "UnsafePointerOutput",
                    UnsafeOutputKind::Handle { .. } => "UnsafeHandleOutput",
                };
                let generic = format!("T{}", generic_types.len());
                generic_types.push(generic.clone());
                dts_args.push(format!("{name}: {strategy}<{generic}>"));
                let allowed_modes = js_allowed_output_modes(output);
                let contract =
                    serialize_output_contract(param.direction, param.optional, &allowed_modes)?;
                preparation.push_str(&format!(
                    "            _manualRecord{index} = __prepareStrategy({name}, '{strategy}', '{}', {contract});\n            _prepared.push(_manualRecord{index});\n",
                    param.name
                ));
                record_names.push(format!("_manualRecord{index}"));
                result_strategies.push((format!("_manualRecord{index}"), generic));
                native_args.push(format!("__strategyArgument(_manualRecord{index})"));
            }
            UnsafeParamKind::Replacement(replacement) => {
                dts_args.push(format!("{name}: UnsafeInterfaceReplacement"));
                let contract = serialize_non_pointee_contract(
                    UnsafeParamDirection::InOut,
                    replacement.nullable,
                )?;
                preparation.push_str(&format!(
                    "            _manualRecord{index} = __prepareStrategy({name}, 'UnsafeInterfaceReplacement', '{}', {contract});\n            _prepared.push(_manualRecord{index});\n",
                    param.name
                ));
                record_names.push(format!("_manualRecord{index}"));
                result_strategies.push((
                    format!("_manualRecord{index}"),
                    "UnsafeInterfaceReplacementResult".into(),
                ));
                native_args.push(format!("__strategyArgument(_manualRecord{index})"));
            }
            UnsafeParamKind::RawFallback { .. } => {
                dts_args.push(format!("{name}: UnsafeRawCall"));
                let contract = serialize_non_pointee_contract(param.direction, param.optional)?;
                preparation.push_str(&format!(
                    "            _manualRecord{index} = __prepareStrategy({name}, 'UnsafeRawCall', '{}', {contract});\n            _prepared.push(_manualRecord{index});\n",
                    param.name
                ));
                record_names.push(format!("_manualRecord{index}"));
                native_args.push(format!("__strategyArgument(_manualRecord{index})"));
            }
            UnsafeParamKind::WritableStorage { pointee_layouts } => {
                dts_args.push(format!("{name}: DynComRawMemory"));
                let contract =
                    serialize_pointee_contract(param.direction, param.optional, pointee_layouts)?;
                preparation.push_str(&format!(
                    "            _manualRecord{index} = __prepareWritableStorage({name}, '{}', {contract});\n            _prepared.push(_manualRecord{index});\n",
                    param.name
                ));
                record_names.push(format!("_manualRecord{index}"));
                native_args.push(format!("__strategyArgument(_manualRecord{index})"));
            }
            UnsafeParamKind::DirectValue | UnsafeParamKind::ExactInterfaceOutput(_) => {
                let typ = render_abi_type(&param.abi_type, layouts)?;
                dts_args.push(format!("{name}: {}", typ.dts_input));
                native_args.push(render_argument(&param.name, &param.abi_type));
            }
        }
    }

    let mut direct_return_generic = None;
    if let Some(output_index) = exec.direct_return_output {
        let output = &exec.outputs[output_index];
        let strategy = match &output.kind {
            UnsafeOutputKind::Pointer { .. } => "UnsafePointerOutput",
            UnsafeOutputKind::Handle { .. } => "UnsafeHandleOutput",
        };
        let generic = format!("T{}", generic_types.len());
        generic_types.push(generic.clone());
        direct_return_generic = Some(generic.clone());
        public_args.push("returnOutput".into());
        dts_args.push(format!("returnOutput: {strategy}<{generic}>"));
        let allowed_modes = js_allowed_output_modes(output);
        let contract = serialize_direct_output_contract(&allowed_modes)?;
        preparation.push_str(&format!(
            "            _returnRecord = __prepareDirectOutput(returnOutput, '{strategy}', 'returnOutput', {contract});\n            _prepared.push(_returnRecord);\n"
        ));
        record_names.push("_returnRecord".into());
    }

    let has_method_fallback = !exec.raw_fallback_reasons.is_empty();
    if has_method_fallback {
        public_args.push("unsafeContract".into());
        dts_args.push("unsafeContract: UnsafeRawCall".into());
        preparation.push_str("            __assertRawContract(unsafeContract);\n");
    }

    let reason_text = method.reasons.join(", ");
    let requirement_text = requirements
        .iter()
        .map(|requirement| {
            format!(
                "{}:{}",
                requirement
                    .parameter_name
                    .as_deref()
                    .or(requirement.source.as_deref())
                    .unwrap_or("method"),
                requirement.strategy
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let record_declarations = if record_names.is_empty() {
        String::new()
    } else {
        format!("        let {};\n", record_names.join(", "))
    };
    validate_parameter_identifiers(
        method,
        exec,
        0..exec.params.len(),
        [
            "DynComRaw",
            "Object",
            "AggregateError",
            "_prepared",
            "_dispatch",
            "_out",
            "_method",
            "_nativeArgs",
            "_error",
            "_cleanupErrors",
            "_unsafeOutputs",
            "_index",
            "_unsafeOutput",
            "_cleanup",
            "_primary",
            "_extracted",
            "_directResult",
            "_finishError",
            "__prepareStrategy",
            "__prepareDirectOutput",
            "__prepareWritableStorage",
            "__strategyArgument",
            "__assertRawContract",
            "__validateStrategySpans",
            "__activateStrategies",
            "__markDispatchEntered",
            "__finishStrategy",
            "__finishDirectOutput",
            "__failStrategy",
            "__releaseExtracted",
            "__attachUnsafeOutputs",
        ]
        .into_iter()
        .map(str::to_string)
        .chain(record_names.iter().cloned())
        .chain((0..result_strategies.len()).map(|index| format!("_manualResult{index}")))
        .chain(
            exec.direct_return_output
                .map(|_| "returnOutput".to_string()),
        )
        .chain(has_method_fallback.then(|| "unsafeContract".to_string())),
    )?;
    let name = safe_method_identifier(&camel_case(&method.projected_name));
    let mut js = format!(
        "    /** @unsafe Manual outbound ABI. Missing facts: {reason_text}. Required strategies: {requirement_text}. */\n    {name}({}) {{\n        const _prepared = [];\n        const _dispatch = DynComRaw.__createDispatchState();\n{record_declarations}        let _out;\n        try {{\n",
        public_args.join(", ")
    );
    js.push_str(&preparation);
    js.push_str(&format!(
        "            const _method = _interface.method({});\n            const _nativeArgs = [{}];\n            __validateStrategySpans(_prepared);\n            __activateStrategies(_prepared);\n            _out = DynComRaw.__invokeAllTracked(_method, this._obj, _nativeArgs, _dispatch);\n            __markDispatchEntered(_prepared, _dispatch);\n        }} catch (_error) {{\n            __markDispatchEntered(_prepared, _dispatch);\n            const _cleanupErrors = [];\n            const _unsafeOutputs = [];\n            for (let _index = _prepared.length - 1; _index >= 0; _index--) {{\n                try {{ const _unsafeOutput = __failStrategy(_prepared[_index]); if (_unsafeOutput) _unsafeOutputs.push(_unsafeOutput); }} catch (_cleanup) {{ _cleanupErrors.push(_cleanup); }}\n            }}\n            const _primary = __attachUnsafeOutputs(_error, _unsafeOutputs);\n            if (_cleanupErrors.length) throw new AggregateError([_primary, ..._cleanupErrors], 'Native call and unsafe output cleanup both failed', {{ cause: _primary }});\n            throw _primary;\n        }}\n",
        method.absolute_slot,
        native_args.join(", ")
    ));
    let mut result_values = Vec::new();
    let mut result_types = Vec::new();
    js.push_str("        const _extracted = [];\n        try {\n");
    if let Some(generic) = direct_return_generic {
        js.push_str(
            "            const _directResult = __finishDirectOutput(_returnRecord, DynComRawPointer.fromAddress(DynCom.asPointerBigint(_out[0])));\n            _extracted.push(_directResult);\n",
        );
        result_values.push("_directResult".into());
        result_types.push(generic);
    } else if exec.return_kind.returns_value() {
        let (dts_return, return_expr) = render_return_value(&exec.return_kind, "_out[0]", layouts)?;
        let conversion = return_expr.expect("returns_value guarantees a return expression");
        js.push_str(&format!(
            "            const _directResult = {conversion};\n            _extracted.push(_directResult);\n"
        ));
        result_values.push("_directResult".into());
        result_types.push(dts_return);
    }
    for (index, (record, result_type)) in result_strategies.iter().enumerate() {
        js.push_str(&format!(
            "            const _manualResult{index} = __finishStrategy({record});\n            _extracted.push(_manualResult{index});\n"
        ));
        result_values.push(format!("_manualResult{index}"));
        result_types.push(result_type.clone());
    }
    match result_values.as_slice() {
        [] => {}
        [value] => js.push_str(&format!("            return {value};\n")),
        values => js.push_str(&format!(
            "            return Object.freeze([{}]);\n",
            values.join(", ")
        )),
    }
    js.push_str(
        "        } catch (_finishError) {\n            const _cleanupErrors = [];\n            const _unsafeOutputs = [];\n            for (let _index = _prepared.length - 1; _index >= 0; _index--) {\n                try { const _unsafeOutput = __failStrategy(_prepared[_index]); if (_unsafeOutput) _unsafeOutputs.push(_unsafeOutput); } catch (_cleanup) { _cleanupErrors.push(_cleanup); }\n            }\n            for (let _index = _extracted.length - 1; _index >= 0; _index--) {\n                try { const _unsafeOutput = __releaseExtracted(_extracted[_index]); if (_unsafeOutput) _unsafeOutputs.push(_unsafeOutput); } catch (_cleanup) { _cleanupErrors.push(_cleanup); }\n            }\n            const _primary = __attachUnsafeOutputs(_finishError, _unsafeOutputs);\n            if (_cleanupErrors.length) throw new AggregateError([_primary, ..._cleanupErrors], 'Unsafe result extraction and cleanup both failed', { cause: _primary });\n            throw _primary;\n        }\n",
    );
    js.push_str("    }\n");
    let dts_return = match result_types.as_slice() {
        [] => "void".into(),
        [result] => result.clone(),
        results => format!("readonly [{}]", results.join(", ")),
    };
    let generics = if generic_types.is_empty() {
        String::new()
    } else {
        format!("<{}>", generic_types.join(", "))
    };
    let dts = format!(
        "    /** @unsafe Manual outbound ABI. Missing facts: {reason_text}. Required strategies: {requirement_text}. */\n    {name}{generics}({}): {dts_return};\n",
        dts_args.join(", ")
    );
    Ok(RenderedMethod {
        registration,
        js,
        dts,
    })
}

fn serialize_pointee_contract(
    direction: UnsafeParamDirection,
    nullable: bool,
    layouts: &BTreeMap<String, Option<UnsafeNativeLayout>>,
) -> Result<String, String> {
    serde_json::to_string(&serde_json::json!({
        "direction": direction.key(),
        "nullable": nullable,
        "pointeeLayouts": layouts,
    }))
    .map_err(|error| error.to_string())
}

fn serialize_non_pointee_contract(
    direction: UnsafeParamDirection,
    nullable: bool,
) -> Result<String, String> {
    serde_json::to_string(&serde_json::json!({
        "direction": direction.key(),
        "nullable": nullable,
        "pointeeLayouts": serde_json::Value::Null,
    }))
    .map_err(|error| error.to_string())
}

fn serialize_output_contract(
    direction: UnsafeParamDirection,
    nullable: bool,
    allowed_modes: &[String],
) -> Result<String, String> {
    serde_json::to_string(&serde_json::json!({
        "direction": direction.key(),
        "nullable": nullable,
        "pointeeLayouts": serde_json::Value::Null,
        "allowedModes": allowed_modes,
    }))
    .map_err(|error| error.to_string())
}

fn serialize_direct_output_contract(allowed_modes: &[String]) -> Result<String, String> {
    serde_json::to_string(&serde_json::json!({
        "allowedModes": allowed_modes,
    }))
    .map_err(|error| error.to_string())
}

struct RenderedType {
    runtime_type: String,
    dts_input: String,
    dts_output: String,
}

fn render_abi_type(
    abi_type: &UnsafeAbiType,
    layouts: &mut LayoutRegistry,
) -> Result<RenderedType, String> {
    let scalar = |runtime: &str, dts: &str| RenderedType {
        runtime_type: format!("DynCom.{runtime}Type()"),
        dts_input: dts.into(),
        dts_output: dts.into(),
    };
    Ok(match abi_type {
        UnsafeAbiType::Bool => scalar("bool", "boolean"),
        UnsafeAbiType::I8 => scalar("i8", "number"),
        UnsafeAbiType::U8 => scalar("u8", "number"),
        UnsafeAbiType::I16 => scalar("i16", "number"),
        UnsafeAbiType::U16 => scalar("u16", "number"),
        UnsafeAbiType::I32 => scalar("i32", "number"),
        UnsafeAbiType::U32 => scalar("u32", "number"),
        UnsafeAbiType::I64 => scalar("i64", "bigint"),
        UnsafeAbiType::U64 => scalar("u64", "bigint"),
        UnsafeAbiType::F32 => scalar("f32", "number"),
        UnsafeAbiType::F64 => scalar("f64", "number"),
        UnsafeAbiType::ISize => scalar("isize", "bigint"),
        UnsafeAbiType::USize => scalar("usize", "bigint"),
        UnsafeAbiType::Guid => RenderedType {
            runtime_type: "DynCom.guidType()".into(),
            dts_input: "WinGuid".into(),
            dts_output: "string".into(),
        },
        UnsafeAbiType::Bstr => RenderedType {
            runtime_type: "DynCom.bstrType()".into(),
            dts_input: "string".into(),
            dts_output: "string".into(),
        },
        UnsafeAbiType::HString => RenderedType {
            runtime_type: "DynCom.hstringType()".into(),
            dts_input: "string".into(),
            dts_output: "string".into(),
        },
        UnsafeAbiType::ComInterface { iid } => RenderedType {
            runtime_type: format!(
                "DynCom.interfaceType(WinGuid.parse({}))",
                serde_json::to_string(iid).map_err(|error| error.to_string())?
            ),
            dts_input: "DynWinRtValue | { readonly nativeValue: DynWinRtValue }".into(),
            dts_output: "DynWinRtValue".into(),
        },
        UnsafeAbiType::Handle { .. } => RenderedType {
            runtime_type: "DynCom.pointerType()".into(),
            dts_input: "bigint".into(),
            dts_output: "bigint".into(),
        },
        UnsafeAbiType::Pointer => RenderedType {
            runtime_type: "DynCom.pointerType()".into(),
            dts_input: "DynComRawMemory | DynComRawPointer".into(),
            dts_output: "DynComRawPointer".into(),
        },
        UnsafeAbiType::NativeAggregate {
            namespace,
            name,
            is_union,
            descriptor,
        } => {
            let variable = layouts.register(namespace, name, *is_union, descriptor);
            RenderedType {
                runtime_type: format!("{variable}.byValueType()"),
                dts_input: "DynWinRtValue".into(),
                dts_output: "DynWinRtValue".into(),
            }
        }
        UnsafeAbiType::Variant => RenderedType {
            runtime_type: "DynCom.variantByValueType()".into(),
            dts_input: "DynWinRtValue".into(),
            dts_output: "DynWinRtValue".into(),
        },
        UnsafeAbiType::PropVariant => RenderedType {
            runtime_type: "DynCom.propVariantType()".into(),
            dts_input: "DynWinRtValue".into(),
            dts_output: "DynWinRtValue".into(),
        },
        UnsafeAbiType::DispatchParams => RenderedType {
            runtime_type: "DynCom.dispatchParamsType()".into(),
            dts_input: "DynWinRtValue".into(),
            dts_output: "DynWinRtValue".into(),
        },
        UnsafeAbiType::ExcepInfo => RenderedType {
            runtime_type: "DynCom.excepInfoType()".into(),
            dts_input: "DynWinRtValue".into(),
            dts_output: "DynWinRtValue".into(),
        },
        UnsafeAbiType::StatStg => RenderedType {
            runtime_type: "DynCom.statStgType()".into(),
            dts_input: "DynWinRtValue".into(),
            dts_output: "DynWinRtValue".into(),
        },
        UnsafeAbiType::Void => {
            return Err("Void cannot be lowered as an unsafe value type".into());
        }
    })
}

fn render_argument(name: &str, abi_type: &UnsafeAbiType) -> String {
    let name = safe_identifier(name);
    match abi_type {
        UnsafeAbiType::Pointer => format!("_rawPointer({name}, '{name}')"),
        UnsafeAbiType::Handle { .. } => format!("DynCom.pointer({name})"),
        UnsafeAbiType::ComInterface { .. } => {
            format!("({name} && {name}.nativeValue ? {name}.nativeValue : {name})")
        }
        UnsafeAbiType::Bool => format!("DynCom.boolValue({name})"),
        UnsafeAbiType::I8 => format!("DynCom.i8Value({name})"),
        UnsafeAbiType::U8 => format!("DynCom.u8Value({name})"),
        UnsafeAbiType::I16 => format!("DynCom.i16({name})"),
        UnsafeAbiType::U16 => format!("DynCom.u16({name})"),
        UnsafeAbiType::I32 => format!("DynCom.i32({name})"),
        UnsafeAbiType::U32 => format!("DynCom.u32({name})"),
        UnsafeAbiType::F32 => format!("DynCom.f32({name})"),
        UnsafeAbiType::F64 => format!("DynCom.f64({name})"),
        UnsafeAbiType::ISize => format!("DynCom.isize({name})"),
        UnsafeAbiType::USize => format!("DynCom.usize({name})"),
        UnsafeAbiType::I64 => format!("DynCom.i64({name})"),
        UnsafeAbiType::U64 => format!("DynCom.u64({name})"),
        UnsafeAbiType::Guid => format!("DynCom.guid({name})"),
        UnsafeAbiType::Bstr => format!("DynCom.bstr({name})"),
        UnsafeAbiType::HString => format!("DynCom.hstring({name})"),
        UnsafeAbiType::NativeAggregate { .. }
        | UnsafeAbiType::Variant
        | UnsafeAbiType::PropVariant
        | UnsafeAbiType::DispatchParams
        | UnsafeAbiType::ExcepInfo
        | UnsafeAbiType::StatStg
        | UnsafeAbiType::Void => name,
    }
}

fn render_return_value(
    return_kind: &UnsafeReturnKind,
    expression: &str,
    layouts: &mut LayoutRegistry,
) -> Result<(String, Option<String>), String> {
    match return_kind {
        UnsafeReturnKind::Void | UnsafeReturnKind::HResult { semantic: false } => {
            Ok(("void".into(), None))
        }
        UnsafeReturnKind::HResult { semantic: true } => Ok((
            "number".into(),
            Some(format!("DynCom.toNumber({expression})")),
        )),
        UnsafeReturnKind::Value(abi_type) => {
            let rendered = render_abi_type(abi_type, layouts)?;
            let conversion = render_abi_return_conversion(abi_type, expression);
            Ok((rendered.dts_output, Some(conversion)))
        }
    }
}

fn render_abi_return_conversion(abi_type: &UnsafeAbiType, expression: &str) -> String {
    match abi_type {
        UnsafeAbiType::Pointer => {
            format!("DynComRawPointer.fromAddress(DynCom.asPointerBigint({expression}))")
        }
        UnsafeAbiType::Handle { .. } => format!("DynCom.asPointerBigint({expression})"),
        UnsafeAbiType::ComInterface { .. }
        | UnsafeAbiType::NativeAggregate { .. }
        | UnsafeAbiType::Variant
        | UnsafeAbiType::PropVariant
        | UnsafeAbiType::DispatchParams
        | UnsafeAbiType::ExcepInfo
        | UnsafeAbiType::StatStg
        | UnsafeAbiType::Void => expression.into(),
        UnsafeAbiType::Bool => format!("DynCom.toBool({expression})"),
        UnsafeAbiType::I8
        | UnsafeAbiType::U8
        | UnsafeAbiType::I16
        | UnsafeAbiType::U16
        | UnsafeAbiType::I32
        | UnsafeAbiType::U32
        | UnsafeAbiType::F32
        | UnsafeAbiType::F64 => format!("DynCom.toNumber({expression})"),
        UnsafeAbiType::ISize => format!("DynCom.toIsizeBigint({expression})"),
        UnsafeAbiType::USize => format!("DynCom.toUsizeBigint({expression})"),
        UnsafeAbiType::I64 => format!("DynCom.toI64Bigint({expression})"),
        UnsafeAbiType::U64 => format!("DynCom.toU64Bigint({expression})"),
        UnsafeAbiType::Guid => format!("DynCom.toGuidString({expression})"),
        UnsafeAbiType::Bstr => format!("DynCom.takeBstr({expression})"),
        UnsafeAbiType::HString => format!("{expression}.toString()"),
    }
}

fn safe_identifier(name: &str) -> String {
    escape_js_binding_name(sanitize_identifier(name))
}

fn safe_method_identifier(name: &str) -> String {
    // Class member names are not bindings; retain the existing public spelling.
    let mut value = sanitize_identifier(name);
    if matches!(
        value.as_str(),
        "class" | "function" | "return" | "default" | "new" | "delete" | "this"
    ) {
        value.push('_');
    }
    value
}

fn sanitize_identifier(name: &str) -> String {
    let mut value = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if value.is_empty() || value.as_bytes()[0].is_ascii_digit() {
        value.insert(0, '_');
    }
    value
}

fn validate_parameter_identifiers(
    method: &UnsafeMethodPlan,
    exec: &UnsafeExecutableMethodPlan,
    parameter_indices: impl IntoIterator<Item = usize>,
    generated_bindings: impl IntoIterator<Item = String>,
) -> Result<(), String> {
    let mut bindings = BTreeMap::new();
    let identity = format!(
        "{}.{}::{}",
        method.declaring_namespace, method.declaring_interface, method.metadata_name
    );
    for name in ["DynCom", "DynComRawPointer", "_interface", "_rawPointer"]
        .into_iter()
        .map(str::to_string)
        .chain(generated_bindings)
    {
        if bindings
            .insert(name.clone(), "generated binding".to_string())
            .is_some()
        {
            return Err(format!(
                "{identity} has colliding generated binding `{name}`"
            ));
        }
    }
    for index in parameter_indices {
        let param = exec.params.get(index).ok_or_else(|| {
            format!("{identity} has an out-of-range public parameter index {index}")
        })?;
        let name = safe_identifier(&param.name);
        let source = format!("parameter {index} (`{}`)", param.name);
        if let Some(existing) = bindings.insert(name.clone(), source.clone()) {
            return Err(format!(
                "{identity} {source} collides with {existing} as JavaScript binding `{name}`"
            ));
        }
    }
    Ok(())
}

pub fn render_unsafe_package_files(
    supports: &[UnsafeInterfaceSupport],
) -> Result<Vec<(String, String)>, String> {
    validate_unsafe_supports(supports)?;
    let mut supports = supports.to_vec();
    supports.sort_by(|left, right| left.interface_name.cmp(&right.interface_name));
    let executable = supports
        .iter()
        .filter(|support| {
            support
                .methods
                .iter()
                .any(|method| method.status != "raw_runtime_blocked")
        })
        .collect::<Vec<_>>();
    let mut short_name_counts = BTreeMap::<&str, usize>::new();
    for support in &executable {
        *short_name_counts
            .entry(support.unsafe_class.as_str())
            .or_default() += 1;
    }
    let unique = executable
        .iter()
        .copied()
        .filter(|support| short_name_counts[support.unsafe_class.as_str()] == 1)
        .collect::<Vec<_>>();
    let runtime_names = [
        "UnsafePointee",
        "UnsafeRawCall",
        "UnsafeCountedBuffer",
        "UnsafeOwnedPointer",
        "UnsafePointerOutput",
        "UnsafeHandleOutput",
        "UnsafeInterfaceReplacement",
        "UnsafeInterfaceReplacementResult",
    ];
    let mut cjs = runtime_names
        .iter()
        .map(|name| format!("exports.{name} = require('./runtime.js').{name};\n"))
        .collect::<String>();
    cjs.push_str(
        &unique
            .iter()
            .map(|support| {
                format!(
                    "exports.{0} = require('./{1}.js').{0};\n",
                    support.unsafe_class, support.module_path
                )
            })
            .collect::<String>(),
    );
    let mut esm = format!(
        "export {{ {} }} from './runtime.js';\n",
        runtime_names.join(", ")
    );
    esm.push_str(
        &unique
            .iter()
            .map(|support| {
                format!(
                    "export {{ {} }} from './{}.js';\n",
                    support.unsafe_class, support.module_path
                )
            })
            .collect::<String>(),
    );
    let dts = esm.clone();
    let support = serde_json::to_string_pretty(&serde_json::json!({
        "schemaVersion": UNSAFE_SUPPORT_SCHEMA_VERSION,
        "interfaces": supports,
    }))
    .map_err(|error| format!("Failed to serialize generated unsafe support: {error}"))?;
    let mut files = vec![
        ("unsafe/index.js".into(), format!("'use strict';\n{cjs}")),
        ("unsafe/index.mjs".into(), esm),
        ("unsafe/index.d.ts".into(), dts),
        (
            "unsafe/package.json".into(),
            "{\n  \"type\": \"commonjs\",\n  \"sideEffects\": false\n}\n".into(),
        ),
        ("unsafe/support.json".into(), format!("{support}\n")),
    ];
    files.extend(render_unsafe_runtime_files());
    Ok(files)
}

fn render_unsafe_runtime_files() -> Vec<(String, String)> {
    let raw_runtime_import = serde_json::to_string(
        &super::super::javascript::render::com_raw_runtime_import_name_for_depth(1),
    )
    .expect("serializing the runtime import name cannot fail");
    let mut js = r#"// Generated by dynwinrt-codegen — do not edit
'use strict';
const {
  DynCom,
  DynComUnsafe,
  DynComRaw,
  DynComRawCleanup,
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawPointer,
} = require(__DYNWINRT_RAW_RUNTIME_IMPORT__);

const tokens = Object.freeze({
  pointee: Symbol('UnsafePointee'),
  raw: Symbol('UnsafeRawCall'),
  output: Symbol('UnsafePointerOutput'),
  owned: Symbol('UnsafeOwnedPointer'),
  handle: Symbol('UnsafeHandleOutput'),
  counted: Symbol('UnsafeCountedBuffer'),
  replacement: Symbol('UnsafeInterfaceReplacement'),
  replacementResult: Symbol('UnsafeInterfaceReplacementResult'),
});

const pointeeState = new WeakMap();
const rawCallState = new WeakMap();
const countedState = new WeakMap();
const outputState = new WeakMap();
const ownedState = new WeakMap();
const handleState = new WeakMap();
const replacementState = new WeakMap();
const replacementResultState = new WeakMap();
const preparationState = new WeakMap();

function brand(instance, prototype, stateMap, state) {
  if (Object.getPrototypeOf(instance) !== prototype) throw new TypeError('Unsafe strategy subclassing is not supported');
  stateMap.set(instance, state);
  return Object.freeze(instance);
}

function stateFor(value, constructor, stateMap, name) {
  if (Object.getPrototypeOf(value) !== constructor.prototype || !stateMap.has(value)) {
    throw new TypeError(`${name} must be an exact generated ${constructor.name}`);
  }
  return stateMap.get(value);
}

function pointerSpan(pointer, width, name) {
  const start = pointer.address;
  const size = BigInt(width);
  const end = start + size;
  const limit = 1n << BigInt(DynComRaw.pointerSize() * 8);
  if (start < 0n || size < 0n || start >= limit || end < start || end > limit) {
    throw new RangeError(`${name} native span overflow`);
  }
  return Object.freeze({ start, end, name });
}

function rawPointer(value, name, nullable) {
  if (value === null && nullable) return DynComRawPointer.null();
  let pointer;
  if (value instanceof DynComRawMemory) pointer = value.pointer();
  else if (value instanceof DynComRawPointer) pointer = value;
  else throw new TypeError(`${name} must be DynComRawMemory or DynComRawPointer${nullable ? ' or null' : ''}`);
  if (pointer.isNull && !nullable) throw new TypeError(`${name} requires a non-null native pointer`);
  return pointer;
}

function argumentValue(value, name, nullable) {
  return rawPointer(value, name, nullable).toValue();
}

function currentPointeeLayout(contract, name) {
  if (!contract || !['in', 'out', 'inout'].includes(contract.direction) || typeof contract.nullable !== 'boolean') {
    throw new TypeError(`${name} has an invalid generated pointee contract`);
  }
  const target = process.arch === 'ia32' ? 'i686' : process.arch;
  if (!['x64', 'i686', 'arm64'].includes(target)
      || !contract.pointeeLayouts
      || !Object.prototype.hasOwnProperty.call(contract.pointeeLayouts, target)) {
    throw new Error(`${name} has no pointee contract for ${process.arch}`);
  }
  const layout = contract.pointeeLayouts[target];
  if (layout !== null && (!Number.isSafeInteger(layout.size) || layout.size <= 0
      || !Number.isSafeInteger(layout.alignment) || layout.alignment <= 0
      || (layout.alignment & (layout.alignment - 1)) !== 0)) {
    throw new TypeError(`${name} has an invalid generated pointee layout`);
  }
  return layout;
}

function preparePointeeValue(value, nullableStrategy, contract, name) {
  const layout = currentPointeeLayout(contract, name);
  const nullable = contract.nullable && nullableStrategy;
  if (value === null) {
    if (!nullable) throw new TypeError(`${name} requires a non-null native pointer`);
    return { argument: DynComRawPointer.null().toValue(), spans: [] };
  }
  if (contract.direction === 'in') {
    return { argument: argumentValue(value, name, nullable), spans: [] };
  }
  if (value instanceof DynComRawPointer && value.isNull) {
    if (!nullable) throw new TypeError(`${name} requires a non-null native pointer`);
    return { argument: value.toValue(), spans: [] };
  }
  if (!(value instanceof DynComRawMemory)) {
    throw new TypeError(`${name} writable pointee requires bounded DynComRawMemory`);
  }
  if (value.released) throw new Error(`${name} writable pointee storage has been released`);
  const pointer = value.pointer();
  if (pointer.isNull) {
    if (!nullable) throw new TypeError(`${name} requires a non-null native pointer`);
    return { argument: pointer.toValue(), spans: [] };
  }
  const spanWidth = layout === null ? value.size : BigInt(layout.size);
  if (spanWidth <= 0n) throw new RangeError(`${name} writable pointee storage must be non-empty`);
  if (value.size < spanWidth) {
    throw new RangeError(`${name} writable pointee storage is smaller than its native layout`);
  }
  if (layout !== null) {
    const alignment = BigInt(layout.alignment);
    if (value.alignment < alignment || pointer.address % alignment !== 0n) {
      throw new RangeError(`${name} writable pointee storage does not satisfy native alignment`);
    }
  }
  return {
    argument: pointer.toValue(),
    spans: [pointerSpan(pointer, spanWidth, name)],
  };
}

class UnsafePointee {
  constructor(token, value, nullable) {
    if (token !== tokens.pointee) throw new TypeError('Use UnsafePointee factory methods');
    return brand(this, UnsafePointee.prototype, pointeeState, { value, nullable });
  }
  static required(value) { return new UnsafePointee(tokens.pointee, value, false); }
  static nullable(value = null) { return new UnsafePointee(tokens.pointee, value, true); }
}

class UnsafeRawCall {
  constructor(token, value, acknowledgement) {
    if (token !== tokens.raw) throw new TypeError('Use UnsafeRawCall factory methods');
    return brand(this, UnsafeRawCall.prototype, rawCallState, { value, acknowledgement });
  }
  static value(value) { return new UnsafeRawCall(tokens.raw, value, false); }
  static acknowledge() { return new UnsafeRawCall(tokens.raw, null, true); }
}

class UnsafeCountedBuffer {
  constructor(token, value, nullable) {
    if (token !== tokens.counted) throw new TypeError('Use UnsafeCountedBuffer factory methods');
    return brand(this, UnsafeCountedBuffer.prototype, countedState, { value, nullable });
  }
  static required(value) { return new UnsafeCountedBuffer(tokens.counted, value, false); }
  static nullable(value = null) { return new UnsafeCountedBuffer(tokens.counted, value, true); }
}

function finalizeOwnedState(state) {
  if (state.released || state.finalized) return state.released;
  state.finalized = true;
  try {
    state.cleanup(state.pointer);
    state.released = true;
  } catch {
    // Finalizers cannot surface cleanup failure. The native resource is leaked
    // rather than risking a second cleanup with unknown partial effects.
  }
  return state.released;
}

const ownedFinalizer = new FinalizationRegistry(finalizeOwnedState);

function releaseOwnedState(state, unregisterToken = null) {
  if (state.released) return;
  if (state.finalized) throw new Error('Unsafe owned pointer finalizer has already run');
  state.cleanup(state.pointer);
  state.released = true;
  if (unregisterToken) ownedFinalizer.unregister(unregisterToken);
}

class UnsafeOwnedPointer {
  constructor(token, pointer, cleanup) {
    if (token !== tokens.owned) throw new TypeError('UnsafeOwnedPointer cannot be constructed directly');
    const unregisterToken = {};
    const state = { pointer, cleanup, released: false, finalized: false, unregisterToken };
    ownedState.set(this, state);
    ownedFinalizer.register(this, state, unregisterToken);
    return Object.freeze(this);
  }
  get pointer() {
    const state = stateFor(this, UnsafeOwnedPointer, ownedState, 'owned pointer');
    if (state.released) throw new Error('Unsafe owned pointer has been released');
    return state.pointer;
  }
  get released() { return stateFor(this, UnsafeOwnedPointer, ownedState, 'owned pointer').released; }
  view(size, alignment) { return DynComRawMemory.fromUnsafePointer(this.pointer, size, alignment); }
  release() {
    const state = stateFor(this, UnsafeOwnedPointer, ownedState, 'owned pointer');
    releaseOwnedState(state, state.unregisterToken);
  }
}

const pointerCleanups = Object.freeze({
  coTaskMem: pointer => DynComRawCleanup.coTaskMemFree(pointer),
  bstr: pointer => DynComRawCleanup.sysFreeString(pointer),
  localAlloc: pointer => DynComRawCleanup.localFree(pointer),
  globalAlloc: pointer => DynComRawCleanup.globalFree(pointer),
  safeArray: pointer => DynComRawCleanup.safeArrayDestroy(pointer),
  closeHandle: pointer => DynComRawCleanup.closeHandle(pointer),
  destroyIcon: pointer => DynComRawCleanup.destroyIcon(pointer),
  deleteObject: pointer => DynComRawCleanup.deleteObject(pointer),
});

class UnsafePointerOutput {
  constructor(token, mode, iid, slot, nullable) {
    if (token !== tokens.output) throw new TypeError('Use UnsafePointerOutput factory methods');
    const exactIid = mode === 'com' ? DynComRaw.__validateGuid(iid) : null;
    const actualSlot = slot ?? DynComRawMemory.allocate(DynComRaw.pointerSize(), DynComRaw.pointerSize());
    if (!(actualSlot instanceof DynComRawMemory)) throw new TypeError('output slot must be DynComRawMemory');
    return brand(this, UnsafePointerOutput.prototype, outputState, {
      mode,
      iid: exactIid,
      slot: actualSlot,
      ownsSlot: slot == null,
      nullable,
      phase: 'fresh',
      dispatchEntered: false,
      failurePointer: undefined,
    });
  }
  static unclassified(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'unclassified', null, slot, nullable); }
  static borrowed(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'borrowed', null, slot, nullable); }
  static comOwned(iid, slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'com', iid, slot, nullable); }
  static coTaskMem(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'coTaskMem', null, slot, nullable); }
  static bstr(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'bstr', null, slot, nullable); }
  static localAlloc(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'localAlloc', null, slot, nullable); }
  static globalAlloc(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'globalAlloc', null, slot, nullable); }
  static safeArray(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'safeArray', null, slot, nullable); }
  static rawResponsibility(slot = null, nullable = false) { return new UnsafePointerOutput(tokens.output, 'raw', null, slot, nullable); }
  takeFailurePointer() {
    return takeFailurePointer(this);
  }
}

class UnsafeHandleOutput {
  constructor(token, output) {
    if (token !== tokens.handle) throw new TypeError('Use UnsafeHandleOutput factory methods');
    return brand(this, UnsafeHandleOutput.prototype, handleState, { output });
  }
  static borrowed(slot = null, nullable = false) { return new UnsafeHandleOutput(tokens.handle, new UnsafePointerOutput(tokens.output, 'borrowed', null, slot, nullable)); }
  static closeHandle(slot = null, nullable = false) { return new UnsafeHandleOutput(tokens.handle, new UnsafePointerOutput(tokens.output, 'closeHandle', null, slot, nullable)); }
  static destroyIcon(slot = null, nullable = false) { return new UnsafeHandleOutput(tokens.handle, new UnsafePointerOutput(tokens.output, 'destroyIcon', null, slot, nullable)); }
  static deleteObject(slot = null, nullable = false) { return new UnsafeHandleOutput(tokens.handle, new UnsafePointerOutput(tokens.output, 'deleteObject', null, slot, nullable)); }
  static rawResponsibility(slot = null, nullable = false) { return new UnsafeHandleOutput(tokens.handle, new UnsafePointerOutput(tokens.output, 'raw', null, slot, nullable)); }
  takeFailurePointer() { return takeFailurePointer(this); }
}

class UnsafeInterfaceReplacementResult {
  constructor(token, previous, current) {
    if (token !== tokens.replacementResult) throw new TypeError('UnsafeInterfaceReplacementResult cannot be constructed directly');
    replacementResultState.set(this, { previous, current, released: false });
    return Object.freeze(this);
  }
  get previous() { return stateFor(this, UnsafeInterfaceReplacementResult, replacementResultState, 'replacement result').previous; }
  get current() { return stateFor(this, UnsafeInterfaceReplacementResult, replacementResultState, 'replacement result').current; }
  release() {
    const state = stateFor(this, UnsafeInterfaceReplacementResult, replacementResultState, 'replacement result');
    if (state.released) return;
    state.previous?.release();
    if (state.current !== state.previous) state.current?.release();
    state.released = true;
  }
}

class UnsafeInterfaceReplacement {
  constructor(token, mode, owner, iid, slot) {
    if (token !== tokens.replacement) throw new TypeError('Use UnsafeInterfaceReplacement factory methods');
    if (!(owner instanceof DynComRawOwnedComPointer)) throw new TypeError('replacement requires DynComRawOwnedComPointer');
    const exactIid = DynComRaw.__validateGuid(iid);
    const actualSlot = slot ?? DynComRawMemory.allocate(DynComRaw.pointerSize(), DynComRaw.pointerSize());
    if (!(actualSlot instanceof DynComRawMemory)) throw new TypeError('replacement slot must be DynComRawMemory');
    return brand(this, UnsafeInterfaceReplacement.prototype, replacementState, {
      mode,
      owner,
      iid: exactIid,
      slot: actualSlot,
      ownsSlot: slot == null,
      phase: 'fresh',
      dispatchEntered: false,
      oldAddress: owner.address,
      invocationOwner: null,
      failurePointer: undefined,
    });
  }
  static consumesOld(owner, iid, slot = null) { return new UnsafeInterfaceReplacement(tokens.replacement, 'consumes', owner, iid, slot); }
  static preservesOld(owner, iid, slot = null) { return new UnsafeInterfaceReplacement(tokens.replacement, 'preserves', owner, iid, slot); }
  static unchanged(owner, iid, slot = null) { return new UnsafeInterfaceReplacement(tokens.replacement, 'unchanged', owner, iid, slot); }
}

const preparedRecords = new WeakSet();

function preparedFor(record) {
  if (Object.getPrototypeOf(record) !== Object.prototype || !preparedRecords.has(record) || !preparationState.has(record)) {
    throw new TypeError('Prepared strategy record is not authentic');
  }
  return preparationState.get(record);
}

function outputStateFor(strategy) {
  if (Object.getPrototypeOf(strategy) === UnsafePointerOutput.prototype) {
    return outputState.get(strategy);
  }
  if (Object.getPrototypeOf(strategy) === UnsafeHandleOutput.prototype) {
    const handle = stateFor(strategy, UnsafeHandleOutput, handleState, 'handle output');
    return stateFor(handle.output, UnsafePointerOutput, outputState, 'handle output');
  }
  return null;
}

function outputStateForExpected(strategy, expected, name) {
  if (expected === 'UnsafePointerOutput') {
    if (!strategy || Object.getPrototypeOf(strategy) !== UnsafePointerOutput.prototype || !outputState.has(strategy)) {
      throw new TypeError(`${name} must be an exact generated UnsafePointerOutput`);
    }
    return outputState.get(strategy);
  }
  if (expected === 'UnsafeHandleOutput') {
    if (!strategy || Object.getPrototypeOf(strategy) !== UnsafeHandleOutput.prototype || !handleState.has(strategy)) {
      throw new TypeError(`${name} must be an exact generated UnsafeHandleOutput`);
    }
    const handle = handleState.get(strategy);
    return stateFor(handle.output, UnsafePointerOutput, outputState, name);
  }
  throw new TypeError(`Unsupported unsafe output strategy ${expected}`);
}

function assertAllowedOutputMode(state, contract, name) {
  if (!contract || contract.allowedModes === undefined) return;
  if (!Array.isArray(contract.allowedModes) || contract.allowedModes.length === 0) {
    throw new TypeError(`${name} has an invalid generated output contract`);
  }
  if (!contract.allowedModes.includes(state.mode)) {
    throw new TypeError(
      `${name} does not allow output mode '${state.mode}'; allowed modes: ${contract.allowedModes.join(', ')}`
    );
  }
}

function ensureFresh(state, name) {
  if (state.phase !== 'fresh') throw new Error(`${name} is ${state.phase}; expected fresh`);
}

function outputSpan(state, name) {
  if (state.slot.released) throw new Error(`${name} output slot has been released`);
  if (state.slot.size < BigInt(DynComRaw.pointerSize())) {
    throw new RangeError(`${name} output slot is smaller than pointer width`);
  }
  const pointer = state.slot.pointer();
  if (pointer.isNull) throw new TypeError(`${name} output slot has a null address`);
  if (pointer.address % BigInt(DynComRaw.pointerSize()) !== 0n) {
    throw new RangeError(`${name} output slot is not pointer-aligned`);
  }
  return pointerSpan(pointer, DynComRaw.pointerSize(), name);
}

function opaquePreparation(record) {
  const opaque = Object.freeze({});
  preparationState.set(opaque, record);
  preparedRecords.add(opaque);
  return opaque;
}

function __prepareStrategy(strategy, expected, name, contract) {
  let record;
  if (expected === 'UnsafePointee') {
    const state = stateFor(strategy, UnsafePointee, pointeeState, name);
    const prepared = preparePointeeValue(state.value, state.nullable, contract, name);
    record = { strategy, kind: expected, argument: prepared.argument, spans: prepared.spans, state: null };
  } else if (expected === 'UnsafeRawCall') {
    const state = stateFor(strategy, UnsafeRawCall, rawCallState, name);
    if (state.acknowledgement) throw new TypeError(`${name} requires UnsafeRawCall.value(...)`);
    const argument = state.value instanceof DynComRawMemory || state.value instanceof DynComRawPointer
      ? argumentValue(state.value, name, false)
      : state.value;
    record = { strategy, kind: expected, argument, spans: [], state: null };
  } else if (expected === 'UnsafeCountedBuffer') {
    const state = stateFor(strategy, UnsafeCountedBuffer, countedState, name);
    const pointer = rawPointer(state.value, name, state.nullable);
    const spans = [];
    if (!pointer.isNull) {
      if (!(state.value instanceof DynComRawMemory)) {
        throw new TypeError(`${name} requires DynComRawMemory so its writable span is known`);
      }
      spans.push(pointerSpan(pointer, state.value.size, name));
    }
    record = { strategy, kind: expected, argument: pointer.toValue(), spans, state: null };
  } else if (expected === 'UnsafePointerOutput' || expected === 'UnsafeHandleOutput') {
    const state = outputStateForExpected(strategy, expected, name);
    assertAllowedOutputMode(state, contract, name);
    ensureFresh(state, name);
    const span = outputSpan(state, name);
    record = { strategy, kind: expected, argument: state.slot.pointer().toValue(), spans: [span], state };
  } else if (expected === 'UnsafeInterfaceReplacement') {
    const state = stateFor(strategy, UnsafeInterfaceReplacement, replacementState, name);
    ensureFresh(state, name);
    const span = outputSpan(state, name);
    record = { strategy, kind: expected, argument: state.slot.pointer().toValue(), spans: [span], state };
  } else {
    throw new TypeError(`Unsupported unsafe strategy ${expected}`);
  }
  return opaquePreparation(record);
}

function __prepareDirectOutput(strategy, expected, name, contract) {
  const state = outputStateForExpected(strategy, expected, name);
  assertAllowedOutputMode(state, contract, name);
  ensureFresh(state, name);
  if (!state.ownsSlot) {
    throw new TypeError(`${name} direct return does not accept a caller-supplied output slot`);
  }
  return opaquePreparation({
    strategy,
    kind: 'DirectOutput',
    expected,
    argument: null,
    spans: [],
    state,
  });
}

function __prepareWritableStorage(value, name, contract) {
  const prepared = preparePointeeValue(value, false, contract, name);
  return opaquePreparation({
    strategy: null,
    kind: 'WritableStorage',
    argument: prepared.argument,
    spans: prepared.spans,
    state: null,
  });
}

function __prepareExactWritableSpan(value, name, optional) {
  if (value === null) {
    if (!optional) throw new TypeError(`${name} requires bounded DynComRawMemory`);
    return opaquePreparation({
      strategy: null,
      kind: 'ExactWritableStorage',
      argument: DynComRawPointer.null().toValue(),
      spans: [],
      state: null,
    });
  }
  if (!(value instanceof DynComRawMemory)) {
    throw new TypeError(`${name} requires bounded DynComRawMemory${optional ? ' or null' : ''}`);
  }
  DynComRaw.__validateExactOutputSlot(value);
  const width = BigInt(DynComRaw.pointerSize());
  const pointer = value.pointer();
  if (!value.readPointer(0).isNull) throw new Error(`${name} output slot must start null`);
  return opaquePreparation({
    strategy: null,
    kind: 'ExactWritableStorage',
    argument: pointer.toValue(),
    spans: [pointerSpan(pointer, width, name)],
    state: null,
  });
}

function __strategyArgument(record) {
  return preparedFor(record).argument;
}

function __assertRawContract(strategy, name = 'unsafeContract') {
  const state = stateFor(strategy, UnsafeRawCall, rawCallState, name);
  if (!state.acknowledgement) {
    throw new TypeError('Use UnsafeRawCall.acknowledge() for a method-level raw contract');
  }
}

function __validateStrategySpans(records) {
  const spans = [];
  const replacementOwners = new Set();
  for (const opaque of records) {
    const record = preparedFor(opaque);
    if (record.kind === 'UnsafeInterfaceReplacement') {
      if (replacementOwners.has(record.state.owner)) {
        throw new RangeError('Replacement owner is used by multiple replacement strategies');
      }
      replacementOwners.add(record.state.owner);
    }
    for (const span of record.spans) {
      for (const existing of spans) {
        if (span.start < existing.end && existing.start < span.end) {
          throw new RangeError(`Unsafe writable spans overlap: ${existing.name} and ${span.name}`);
        }
      }

      spans.push(span);
    }
  }
}

function rollbackActivation(record) {
  const state = record.state;
  try {
    if (record.kind === 'DirectOutput' && state.phase === 'prepared') {
      state.phase = 'fresh';
      state.dispatchEntered = false;
      return;
    }
    if (record.kind === 'UnsafeInterfaceReplacement' && state.mode === 'consumes' && state.phase === 'prepared') {
      const pointer = state.slot.readPointer(0);
      state.slot.writePointer(0, DynComRawPointer.null());
      if (pointer.isNull) throw new Error('Consumes-old rollback found a null slot');
      state.owner = DynComRawOwnedComPointer.assumeTransferred(pointer);
    } else if (state?.phase === 'prepared') {
      state.slot.writePointer(0, DynComRawPointer.null());
    }
    if (record.kind === 'UnsafeInterfaceReplacement' && state.invocationOwner !== null) {
      state.invocationOwner.release();
      state.invocationOwner = null;
    }
    if (state) {
      state.phase = 'fresh';
      state.dispatchEntered = false;
    }
  } catch (error) {
    if (state) state.phase = 'activation-failed';
    throw error;
  }
}

function __activateStrategies(records) {
  const activated = [];
  try {
    for (const opaque of records) {
      const record = preparedFor(opaque);
      if (record.kind === 'DirectOutput') {
        ensureFresh(record.state, record.expected);
        record.state.phase = 'prepared';
        activated.push(record);
      } else if (record.kind === 'UnsafePointerOutput' || record.kind === 'UnsafeHandleOutput') {
        ensureFresh(record.state, record.kind);
        record.state.slot.writePointer(0, DynComRawPointer.null());
        record.state.phase = 'prepared';
        activated.push(record);
      } else if (record.kind === 'UnsafeInterfaceReplacement' && record.state.mode !== 'consumes') {
        ensureFresh(record.state, record.kind);
        record.state.invocationOwner = record.state.owner.retain();
        try {
          record.state.slot.writePointer(0, record.state.owner.pointer());
          record.state.phase = 'prepared';
          activated.push(record);
        } catch (error) {
          record.state.invocationOwner.release();
          record.state.invocationOwner = null;
          throw error;
        }
      }
    }
    for (const opaque of records) {
      const record = preparedFor(opaque);
      if (record.kind === 'UnsafeInterfaceReplacement' && record.state.mode === 'consumes') {
        ensureFresh(record.state, record.kind);
        record.state.owner.transferTo(record.state.slot);
        record.state.phase = 'prepared';
        activated.push(record);
      }
    }
  } catch (error) {
    const rollbackErrors = [];
    for (let index = activated.length - 1; index >= 0; index--) {
      try { rollbackActivation(activated[index]); } catch (rollbackError) { rollbackErrors.push(rollbackError); }
    }
    if (rollbackErrors.length) throw new AggregateError([error, ...rollbackErrors], 'Unsafe strategy activation and rollback both failed', { cause: error });
    throw error;
  }
}

function __markDispatchEntered(records, dispatch) {
  if (!DynComRaw.__dispatchEntered(dispatch)) return;
  for (const opaque of records) {
    const record = preparedFor(opaque);
    if (record.state?.phase === 'prepared') record.state.dispatchEntered = true;
  }
}

function takeOutputPointer(state) {
  const pointer = state.slot.readPointer(0);
  state.slot.writePointer(0, DynComRawPointer.null());
  if (state.ownsSlot) state.slot.release();
  return pointer;
}

function cleanupOutputPointer(state, pointer) {
  if (pointer.isNull) return;
  if (state.mode === 'com') {
    DynComRawOwnedComPointer.assumeTransferred(pointer).release();
  } else if (pointerCleanups[state.mode]) {
    pointerCleanups[state.mode](pointer);
  }
}

function finishOutput(state) {
  if (state.phase !== 'prepared') throw new Error(`Unsafe output is ${state.phase}; expected prepared`);
  const pointer = state.slot.readPointer(0);
  if (pointer.isNull && !state.nullable) throw new Error('Required pointer output was null');
  if (pointer.isNull) {
    takeOutputPointer(state);
    state.phase = 'finished';
    return null;
  }
  if (state.mode === 'com') {
    const managed = DynComUnsafe.borrowComPointer(pointer.address, state.iid);
    try {
      const extracted = takeOutputPointer(state);
      DynComRawOwnedComPointer.assumeTransferred(extracted).release();
      state.phase = 'finished';
      return managed;
    } catch (error) {
      managed.release();
      throw error;
    }
  }
  const extracted = takeOutputPointer(state);
  state.phase = 'finished';
  if (pointerCleanups[state.mode]) {
    return new UnsafeOwnedPointer(tokens.owned, extracted, pointerCleanups[state.mode]);
  }
  return extracted;
}

function __finishDirectOutput(record, pointer) {
  const prepared = preparedFor(record);
  if (prepared.kind !== 'DirectOutput') {
    throw new TypeError(`${prepared.kind} is not a direct-return output record`);
  }
  const state = prepared.state;
  if (state.phase !== 'prepared') throw new Error(`Unsafe direct output is ${state.phase}; expected prepared`);
  if (state.ownsSlot && !state.slot.released) state.slot.release();
  if (pointer.isNull && !state.nullable) {
    state.phase = 'failed';
    throw new Error('Required pointer output was null');
  }
  if (pointer.isNull) {
    state.phase = 'finished';
    return null;
  }
  if (state.mode === 'com') {
    let managed;
    try {
      managed = DynComUnsafe.borrowComPointer(pointer.address, state.iid);
    } catch (error) {
      state.phase = 'failed';
      try {
        DynComRawOwnedComPointer.assumeTransferred(pointer).release();
      } catch (cleanupError) {
        throw new AggregateError([error, cleanupError], 'Direct COM return validation and cleanup both failed', { cause: error });
      }
      throw error;
    }
    try {
      DynComRawOwnedComPointer.assumeTransferred(pointer).release();
      state.phase = 'finished';
      return managed;
    } catch (error) {
      state.phase = 'failed';
      managed.release();
      throw error;
    }
  }
  state.phase = 'finished';
  if (pointerCleanups[state.mode]) {
    return new UnsafeOwnedPointer(tokens.owned, pointer, pointerCleanups[state.mode]);
  }
  return pointer;
}

function finishReplacement(state) {
  if (state.phase !== 'prepared') throw new Error(`Interface replacement is ${state.phase}; expected prepared`);
  const pointer = state.slot.readPointer(0);
  if (state.mode === 'unchanged' && pointer.address !== state.oldAddress) {
    throw new Error('Interface replacement changed an unchanged-contract slot');
  }
  if (!pointer.isNull && pointer.address !== state.oldAddress) {
    const verified = DynComUnsafe.borrowComPointer(pointer.address, state.iid);
    verified.release();
  }
  let previous = null;
  if (state.mode !== 'consumes') {
    if (state.invocationOwner === null) {
      throw new Error('Interface replacement invocation owner is missing');
    }
    if (state.owner.released) {
      previous = state.invocationOwner;
    } else {
      state.invocationOwner.release();
      previous = state.owner;
    }
    state.invocationOwner = null;
  }
  const extracted = takeOutputPointer(state);
  state.phase = 'finished';
  if (state.mode !== 'consumes' && extracted.address === state.oldAddress) {
    return new UnsafeInterfaceReplacementResult(tokens.replacementResult, previous, previous);
  }
  const current = extracted.isNull ? null : DynComRawOwnedComPointer.assumeTransferred(extracted);
  return new UnsafeInterfaceReplacementResult(
    tokens.replacementResult,
    previous,
    current,
  );
}

function __finishStrategy(record) {
  const prepared = preparedFor(record);
  if (prepared.kind === 'UnsafePointerOutput' || prepared.kind === 'UnsafeHandleOutput') {
    return finishOutput(prepared.state);
  }
  if (prepared.kind === 'UnsafeInterfaceReplacement') return finishReplacement(prepared.state);
  throw new TypeError(`${prepared.kind} does not produce an output result`);
}

function preserveFailurePointer(state, pointer) {
  state.failurePointer = pointer;
  return Object.freeze({ strategy: state.mode, pointer });
}

function failOutput(state) {
  if (state.phase !== 'prepared') return null;
  const pointer = takeOutputPointer(state);
  if (state.mode === 'raw' || state.mode === 'unclassified' || state.mode === 'borrowed') {
    state.phase = 'failed';
    return preserveFailurePointer(state, pointer);
  }
  try {
    cleanupOutputPointer(state, pointer);
    state.phase = 'failed';
  } catch (error) {
    state.failurePointer = pointer;
    state.phase = 'cleanup-failed';
    throw error;
  }
  return null;
}

function failDirectOutput(state) {
  if (state.phase !== 'prepared') return null;
  if (state.ownsSlot && !state.slot.released) state.slot.release();
  state.phase = 'failed';
  return null;
}

function failReplacement(state) {
  if (state.phase !== 'prepared') return null;
  if (!state.dispatchEntered) {
    rollbackActivation({ kind: 'UnsafeInterfaceReplacement', state });
    return null;
  }
  try {
    const pointer = takeOutputPointer(state);
    state.phase = 'failed';
    if (!pointer.isNull && pointer.address !== state.oldAddress) {
      DynComRawOwnedComPointer.assumeTransferred(pointer).release();
    }
  } finally {
    if (state.invocationOwner !== null) {
      state.invocationOwner.release();
      state.invocationOwner = null;
    }
  }
  return null;
}

function __failStrategy(record) {
  const prepared = preparedFor(record);
  if (prepared.kind === 'DirectOutput') {
    return failDirectOutput(prepared.state);
  }
  if (prepared.kind === 'UnsafePointerOutput' || prepared.kind === 'UnsafeHandleOutput') {
    return failOutput(prepared.state);
  }
  if (prepared.kind === 'UnsafeInterfaceReplacement') return failReplacement(prepared.state);
  return null;
}

function takeFailurePointer(strategy) {
  let state = outputStateFor(strategy);
  if (!state && Object.getPrototypeOf(strategy) === UnsafeInterfaceReplacement.prototype) {
    state = stateFor(strategy, UnsafeInterfaceReplacement, replacementState, 'interface replacement');
  }
  if (!state || !['failed', 'cleanup-failed'].includes(state.phase) || state.failurePointer === undefined) {
    throw new Error('No raw failure pointer is available');
  }
  const pointer = state.failurePointer;
  state.failurePointer = undefined;
  state.phase = 'failure-taken';
  return pointer;
}

function __releaseExtracted(value) {
  if (value == null) return null;
  if (Object.getPrototypeOf(value) === UnsafeOwnedPointer.prototype && ownedState.has(value)) {
    value.release();
    return null;
  }
  if (Object.getPrototypeOf(value) === UnsafeInterfaceReplacementResult.prototype && replacementResultState.has(value)) {
    value.release();
    return null;
  }
  if (value instanceof DynComRawPointer) return Object.freeze({ strategy: 'raw', pointer: value });
  if (typeof value.release === 'function') {
    value.release();
    return null;
  }
  return null;
}

function __attachUnsafeOutputs(error, outputs) {
  if (outputs.length === 0) return error;
  Object.defineProperty(error, 'unsafeOutputs', {
    configurable: false,
    enumerable: true,
    writable: false,
    value: Object.freeze(outputs.slice()),
  });
  return error;
}

for (const constructor of [
  UnsafePointee,
  UnsafeRawCall,
  UnsafeCountedBuffer,
  UnsafeOwnedPointer,
  UnsafePointerOutput,
  UnsafeHandleOutput,
  UnsafeInterfaceReplacement,
  UnsafeInterfaceReplacementResult,
]) {
  Object.freeze(constructor.prototype);
  Object.freeze(constructor);
}

exports.UnsafePointee = UnsafePointee;
exports.UnsafeRawCall = UnsafeRawCall;
exports.UnsafeCountedBuffer = UnsafeCountedBuffer;
exports.UnsafeOwnedPointer = UnsafeOwnedPointer;
exports.UnsafePointerOutput = UnsafePointerOutput;
exports.UnsafeHandleOutput = UnsafeHandleOutput;
exports.UnsafeInterfaceReplacement = UnsafeInterfaceReplacement;
exports.UnsafeInterfaceReplacementResult = UnsafeInterfaceReplacementResult;
Object.defineProperties(exports, {
  __prepareStrategy: { value: __prepareStrategy },
  __prepareDirectOutput: { value: __prepareDirectOutput },
  __prepareWritableStorage: { value: __prepareWritableStorage },
  __prepareExactWritableSpan: { value: __prepareExactWritableSpan },
  __strategyArgument: { value: __strategyArgument },
  __assertRawContract: { value: __assertRawContract },
  __validateStrategySpans: { value: __validateStrategySpans },
  __activateStrategies: { value: __activateStrategies },
  __markDispatchEntered: { value: __markDispatchEntered },
  __finishStrategy: { value: __finishStrategy },
  __finishDirectOutput: { value: __finishDirectOutput },
  __failStrategy: { value: __failStrategy },
  __releaseExtracted: { value: __releaseExtracted },
  __attachUnsafeOutputs: { value: __attachUnsafeOutputs },
});
/*__TEST_EXPORTS__*/
"#
    .replace("__DYNWINRT_RAW_RUNTIME_IMPORT__", &raw_runtime_import);
    let test_exports =
        if std::env::var("DYNWINRT_CODEGEN_TEST_STRATEGY_RUNTIME").as_deref() == Ok("1") {
            r#"Object.defineProperties(exports, {
  __testRunOwnedFinalizer: {
    value(value) {
      const state = stateFor(value, UnsafeOwnedPointer, ownedState, 'owned pointer');
      return finalizeOwnedState(state);
    },
  },
  __testCreateOwnedPointer: {
    value(cleanup) {
      if (typeof cleanup !== 'function') throw new TypeError('cleanup must be a function');
      return new UnsafeOwnedPointer(tokens.owned, DynComRawPointer.null(), cleanup);
    },
  },
});"#
        } else {
            ""
        };
    js = js.replace("/*__TEST_EXPORTS__*/", test_exports);
    let dts = r#"// Generated by dynwinrt-codegen — do not edit
import type {
  DynComRawMemory,
  DynComRawOwnedComPointer,
  DynComRawPointer,
  DynWinRtValue,
  WinGuid,
} from __DYNWINRT_RAW_RUNTIME_IMPORT__;

export type UnsafeRawArgument = DynWinRtValue | DynComRawMemory | DynComRawPointer;
export type UnsafePointerResult = DynComRawPointer | DynWinRtValue | UnsafeOwnedPointer | null;
export type UnsafeHandleResult = DynComRawPointer | UnsafeOwnedPointer | null;

export declare class UnsafePointee {
  private constructor();
  static required(value: DynComRawMemory | DynComRawPointer): UnsafePointee;
  static nullable(value?: DynComRawMemory | DynComRawPointer | null): UnsafePointee;
}

export declare class UnsafeRawCall {
  private constructor();
  static value(value: UnsafeRawArgument): UnsafeRawCall;
  static acknowledge(): UnsafeRawCall;
}

export declare class UnsafeCountedBuffer {
  private constructor();
  static required(value: DynComRawMemory | DynComRawPointer): UnsafeCountedBuffer;
  static nullable(value?: DynComRawMemory | DynComRawPointer | null): UnsafeCountedBuffer;
}

export declare class UnsafeOwnedPointer {
  private constructor();
  readonly pointer: DynComRawPointer;
  readonly released: boolean;
  view(size: bigint | number, alignment: bigint | number): DynComRawMemory;
  release(): void;
}

export declare class UnsafePointerOutput<T = UnsafePointerResult> {
  private constructor();
  private readonly __resultType: (value: T) => T;
  static unclassified(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<DynComRawPointer | null>;
  static borrowed(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<DynComRawPointer | null>;
  static comOwned(iid: WinGuid, slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<DynWinRtValue | null>;
  static coTaskMem(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<UnsafeOwnedPointer | null>;
  static bstr(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<UnsafeOwnedPointer | null>;
  static localAlloc(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<UnsafeOwnedPointer | null>;
  static globalAlloc(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<UnsafeOwnedPointer | null>;
  static safeArray(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<UnsafeOwnedPointer | null>;
  static rawResponsibility(slot?: DynComRawMemory | null, nullable?: boolean): UnsafePointerOutput<DynComRawPointer | null>;
  takeFailurePointer(): DynComRawPointer;
}

export declare class UnsafeHandleOutput<T = UnsafeHandleResult> {
  private constructor();
  private readonly __resultType: (value: T) => T;
  static borrowed(slot?: DynComRawMemory | null, nullable?: boolean): UnsafeHandleOutput<DynComRawPointer | null>;
  static closeHandle(slot?: DynComRawMemory | null, nullable?: boolean): UnsafeHandleOutput<UnsafeOwnedPointer | null>;
  static destroyIcon(slot?: DynComRawMemory | null, nullable?: boolean): UnsafeHandleOutput<UnsafeOwnedPointer | null>;
  static deleteObject(slot?: DynComRawMemory | null, nullable?: boolean): UnsafeHandleOutput<UnsafeOwnedPointer | null>;
  static rawResponsibility(slot?: DynComRawMemory | null, nullable?: boolean): UnsafeHandleOutput<DynComRawPointer | null>;
  takeFailurePointer(): DynComRawPointer;
}

export declare class UnsafeInterfaceReplacementResult {
  private constructor();
  readonly previous: DynComRawOwnedComPointer | null;
  readonly current: DynComRawOwnedComPointer | null;
  release(): void;
}

export declare class UnsafeInterfaceReplacement {
  private constructor();
  static consumesOld(owner: DynComRawOwnedComPointer, iid: WinGuid, slot?: DynComRawMemory | null): UnsafeInterfaceReplacement;
  static preservesOld(owner: DynComRawOwnedComPointer, iid: WinGuid, slot?: DynComRawMemory | null): UnsafeInterfaceReplacement;
  static unchanged(owner: DynComRawOwnedComPointer, iid: WinGuid, slot?: DynComRawMemory | null): UnsafeInterfaceReplacement;
}
"#
    .replace("__DYNWINRT_RAW_RUNTIME_IMPORT__", &raw_runtime_import);
    vec![
        ("unsafe/runtime.js".into(), js),
        ("unsafe/runtime.d.ts".into(), dts),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::com::capability::MetadataFileIdentity;
    use crate::codegen::com::unsafe_ir::windows_relative_path_key;
    use crate::com_metadata::{
        ComInterfaceMeta, InterfaceMeta, MethodMeta, RawComMethod, RawComParam, RawComType,
        RawConstness, RawLayoutKind, RawNamedKind, RawNativeField, RawNativeLayout,
        RawNativeLayoutSet, RawNativeType, RawPacking, RawParamDirection, RawSafeArrayEvidence,
        RawSafeArrayOwnership, RawSafeArrayVartype,
    };

    fn raw(native_type: RawNativeType, pointer_depth: usize) -> RawComType {
        RawComType {
            native_type,
            underlying: None,
            pointer_depth,
            constness: RawConstness::Unspecified,
        }
    }

    fn method(
        name: &str,
        slot: usize,
        params: Vec<RawComParam>,
        return_type: RawComType,
    ) -> RawComMethod {
        RawComMethod {
            declaring_namespace: "Tests".into(),
            declaring_interface: "ITest".into(),
            declaring_iid: "00000000-0000-0000-c000-000000000046".into(),
            metadata_name: name.into(),
            projected_name: name.into(),
            vtable_index: slot,
            params,
            return_type,
            semantic_hresult: None,
            enumerator_next: None,
            exact_contract: None,
            interface_replacement_contracts: Vec::new(),
            output_ownership_contracts: Vec::new(),
            exact_null_input_contracts: Vec::new(),
            exact_parameter_direction_contracts: Vec::new(),
            exact_interface_output_call: None,
            safe_array_contract_error: None,
        }
    }

    fn param(name: &str, typ: RawComType, direction: RawParamDirection) -> RawComParam {
        RawComParam {
            name: name.into(),
            typ,
            direction,
            optional: false,
            const_attribute: false,
            native_array: None,
            native_array_count_const: None,
            string_pointer_array: None,
            free_with: None,
            safe_array_evidence: None,
            exact_interface_output: None,
        }
    }

    fn interface(raw_methods: Vec<RawComMethod>) -> ComInterfaceMeta {
        let methods = raw_methods
            .iter()
            .map(|method| MethodMeta {
                name: method.metadata_name.clone(),
                vtable_index: method.vtable_index,
                ..MethodMeta::default()
            })
            .collect();
        ComInterfaceMeta {
            interface: InterfaceMeta {
                namespace: "Tests".into(),
                name: "ITest".into(),
                iid: "00000000-0000-0000-c000-000000000046".into(),
                methods,
                ..InterfaceMeta::default()
            },
            base_offset: 3,
            is_iunknown_rooted: true,
            base_chain: Vec::new(),
            base_iids: Vec::new(),
            coclass_clsid: None,
            coclass_name: None,
            own_methods_start: 3,
            referenced_enums: Vec::new(),
            raw_referenced_enums: Some(Vec::new()),
            raw_methods: Some(raw_methods),
        }
    }

    fn identity() -> MetadataSetIdentity {
        MetadataSetIdentity {
            set_sha256: "00".into(),
            files: vec![MetadataFileIdentity {
                file: "test.winmd".into(),
                package: "test-metadata".into(),
                version: "1".into(),
                sha256: "00".into(),
            }],
            definition_files: BTreeMap::new(),
        }
    }

    fn generate_unsafe_interface_files_with_identity(
        meta: &ComInterfaceMeta,
        metadata: MetadataSetIdentity,
    ) -> Result<UnsafeGeneratedOutput, String> {
        generate_unsafe_interface_files_with_metadata(meta, &metadata)
    }

    fn parameter_fixture(names: &[&str], manual: bool) -> Result<UnsafeGeneratedOutput, String> {
        let mut params = names
            .iter()
            .map(|name| param(name, raw(RawNativeType::U32, 0), RawParamDirection::In))
            .collect::<Vec<_>>();
        if manual {
            params.push(param(
                "output",
                raw(RawNativeType::Void, 2),
                RawParamDirection::Out,
            ));
        }
        generate_unsafe_interface_files_with_identity(
            &interface(vec![method("Var", 3, params, raw(RawNativeType::Void, 0))]),
            identity(),
        )
    }

    #[test]
    fn unsafe_parameters_escape_reserved_and_restricted_bindings() {
        let names = [
            "var",
            "const",
            "let",
            "for",
            "catch",
            "with",
            "enum",
            "implements",
            "interface",
            "package",
            "private",
            "yield",
            "await",
            "arguments",
            "eval",
            "debugger",
        ];
        for manual in [false, true] {
            let output = parameter_fixture(&names, manual).unwrap();
            let js = output.js.unwrap();
            let dts = output.dts.unwrap();
            for name in names {
                assert!(js.contains(&format!("DynCom.u32({name}_)")), "{js}");
                assert!(dts.contains(&format!("{name}_: number")), "{dts}");
            }
            assert!(js.contains("var(var_, const_, let_, for_"));
            assert!(!js.contains("var_(var_"));
        }
    }

    #[test]
    fn unsafe_parameters_preserve_spelling_and_sanitize_invalid_identifiers() {
        let names = [
            "hwndMDI",
            "dwReserved",
            "URLValue",
            "async",
            "of",
            "undefined",
            "_unrelated",
            "1value",
            "value-with-hyphen",
            "",
            "$value",
        ];
        let expected = [
            "hwndMDI",
            "dwReserved",
            "URLValue",
            "async",
            "of",
            "undefined",
            "_unrelated",
            "_1value",
            "value_with_hyphen",
            "_",
            "_value",
        ];
        for manual in [false, true] {
            let output = parameter_fixture(&names, manual).unwrap();
            let js = output.js.unwrap();
            let dts = output.dts.unwrap();
            for name in expected {
                assert!(js.contains(&format!("DynCom.u32({name})")), "{js}");
                assert!(dts.contains(&format!("{name}: number")), "{dts}");
            }
        }
    }

    #[test]
    fn unsafe_parameter_collisions_fail_closed_after_escaping_or_sanitizing() {
        for names in [
            ["var", "var_"],
            ["eval", "eval_"],
            ["value", "value"],
            ["", "_"],
            ["1value", "_1value"],
            ["value-with-hyphen", "value_with_hyphen"],
            ["$value", "_value"],
        ] {
            for manual in [false, true] {
                let error = parameter_fixture(&names, manual).unwrap_err();
                assert!(error.contains("Tests.ITest::Var"), "{error}");
                assert!(error.contains("parameter 1"), "{error}");
                assert!(error.contains("collides with parameter 0"), "{error}");
            }
        }
    }

    #[test]
    fn unsafe_parameters_cannot_shadow_generated_bindings() {
        for name in [
            "_out",
            "_interface",
            "_rawPointer",
            "DynCom",
            "DynComRawPointer",
        ] {
            let error = parameter_fixture(&[name], false).unwrap_err();
            assert!(error.contains("collides with generated binding"), "{error}");
        }
        for name in [
            "_prepared",
            "_dispatch",
            "_out",
            "_nativeArgs",
            "_manualRecord1",
            "DynComRaw",
            "__prepareStrategy",
            "_unsafeOutputs",
        ] {
            let error = parameter_fixture(&[name], true).unwrap_err();
            assert!(error.contains("collides with generated binding"), "{error}");
        }
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![method(
                "GetPointer",
                3,
                vec![param(
                    "returnOutput",
                    raw(RawNativeType::U32, 0),
                    RawParamDirection::In,
                )],
                raw(RawNativeType::Void, 1),
            )]),
            identity(),
        );
        let error = output.unwrap_err();
        assert!(
            error.contains("JavaScript binding `returnOutput`"),
            "{error}"
        );
    }

    #[test]
    fn partial_companion_emits_only_metadata_complete_methods() {
        let complete = method("GetURL", 3, Vec::new(), raw(RawNativeType::I32, 0));
        let manual = method(
            "Allocate",
            4,
            vec![param(
                "value",
                raw(RawNativeType::Void, 2),
                RawParamDirection::Out,
            )],
            raw(RawNativeType::I32, 0),
        );
        let blocked = method(
            "UseRecord",
            5,
            vec![param(
                "record",
                raw(
                    RawNativeType::Named {
                        namespace: "Tests".into(),
                        name: "Incomplete".into(),
                        kind: RawNamedKind::Struct,
                        iid: None,
                        layout: None,
                    },
                    0,
                ),
                RawParamDirection::In,
            )],
            raw(RawNativeType::I32, 0),
        );
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![complete, manual, blocked]),
            identity(),
        )
        .expect("partial unsafe companion");

        assert_eq!(output.metadata_complete_methods, 1);
        assert_eq!(output.manual_methods, 1);
        assert_eq!(output.blocked_methods, 1);
        let js = output.js.as_deref().expect("executable JavaScript");
        let dts = output.dts.as_deref().expect("executable declarations");
        assert!(js.contains("getURL()"));
        assert!(js.contains("allocate(value)"));
        assert!(js.contains("__prepareStrategy(value, 'UnsafePointerOutput'"));
        assert!(js.contains("__failStrategy(_prepared[_index])"));
        assert!(js.contains("__finishStrategy(_manualRecord0)"));
        assert!(
            dts.contains("allocate<T0>(value: UnsafePointerOutput<T0>): readonly [number, T0]")
        );
        assert!(!js.contains("useRecord("));
        assert!(!js.contains("implementation"));
        assert!(dts.contains("private constructor()"));
        assert_eq!(
            output
                .support
                .methods
                .iter()
                .map(|method| method.status.as_str())
                .collect::<Vec<_>>(),
            vec![
                "raw_metadata_complete",
                "raw_manual_contract",
                "raw_runtime_blocked"
            ]
        );

        let repeated = generate_unsafe_interface_files_with_identity(
            &interface(vec![
                method("GetURL", 3, Vec::new(), raw(RawNativeType::I32, 0)),
                method(
                    "Allocate",
                    4,
                    vec![param(
                        "value",
                        raw(RawNativeType::Void, 2),
                        RawParamDirection::Out,
                    )],
                    raw(RawNativeType::I32, 0),
                ),
                method(
                    "UseRecord",
                    5,
                    vec![param(
                        "record",
                        raw(
                            RawNativeType::Named {
                                namespace: "Tests".into(),
                                name: "Incomplete".into(),
                                kind: RawNamedKind::Struct,
                                iid: None,
                                layout: None,
                            },
                            0,
                        ),
                        RawParamDirection::In,
                    )],
                    raw(RawNativeType::I32, 0),
                ),
            ]),
            identity(),
        )
        .expect("deterministic companion");
        assert_eq!(output.js, repeated.js);
        assert_eq!(output.dts, repeated.dts);
        assert_eq!(
            serde_json::to_vec(&output.support).unwrap(),
            serde_json::to_vec(&repeated.support).unwrap()
        );
    }

    #[test]
    fn generated_unsafe_files_honor_custom_runtime_imports() {
        let previous = crate::codegen::project::get_import_name();
        crate::codegen::project::set_import_name("../dist/com.js");
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![method(
                "GetValue",
                3,
                Vec::new(),
                raw(RawNativeType::I32, 0),
            )]),
            identity(),
        )
        .unwrap();
        let runtime = render_unsafe_runtime_files();
        crate::codegen::project::set_import_name(&previous);

        for content in [output.js.unwrap(), output.dts.unwrap()] {
            assert!(content.contains("\"../../../dist/com-unsafe-raw.js\""));
            assert!(!content.contains("@microsoft/dynwinrt/com/unsafe/raw"));
        }
        for (_, content) in runtime {
            assert!(content.contains("\"../../dist/com-unsafe-raw.js\""));
            assert!(!content.contains("@microsoft/dynwinrt/com/unsafe/raw"));
        }
    }

    #[test]
    fn bstr_and_raw_pointer_inputs_use_exact_runtime_conversions() {
        let bstr = raw(
            RawNativeType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: "BSTR".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            0,
        );
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![method(
                "OpenNamespace",
                3,
                vec![
                    param("name", bstr, RawParamDirection::In),
                    param(
                        "context",
                        raw(
                            RawNativeType::Named {
                                namespace: "Tests".into(),
                                name: "IContext".into(),
                                kind: RawNamedKind::Interface,
                                iid: Some("00000002-0000-0000-c000-000000000046".into()),
                                layout: None,
                            },
                            0,
                        ),
                        RawParamDirection::In,
                    ),
                    param(
                        "output",
                        raw(
                            RawNativeType::Named {
                                namespace: "Tests".into(),
                                name: "IOutput".into(),
                                kind: RawNamedKind::Interface,
                                iid: Some("00000001-0000-0000-c000-000000000046".into()),
                                layout: None,
                            },
                            2,
                        ),
                        RawParamDirection::Out,
                    ),
                ],
                raw(RawNativeType::Void, 0),
            )]),
            identity(),
        )
        .expect("BSTR/raw pointer companion");

        let js = output.js.as_deref().expect("executable JavaScript");
        let dts = output.dts.as_deref().expect("executable declarations");
        assert!(js.contains("openNamespace(name, context, output)"));
        assert!(js.contains("DynCom.bstrType()"));
        assert!(js.contains("DynCom.bstr(name)"));
        assert!(js.contains(
            "DynCom.interfaceType(WinGuid.parse(\"00000002-0000-0000-c000-000000000046\"))"
        ));
        assert!(js.contains("(context && context.nativeValue ? context.nativeValue : context)"));
        assert!(js.contains("_rawPointer(output, 'output')"));
        assert!(!js.contains("DynComRawStructLayout.fromDescriptor"));
        assert!(dts.contains(
            "openNamespace(name: string, context: DynWinRtValue | { readonly nativeValue: DynWinRtValue }, output: DynComRawMemory | DynComRawPointer): void"
        ));
        assert_eq!(
            render_abi_return_conversion(&UnsafeAbiType::Bstr, "result"),
            "DynCom.takeBstr(result)"
        );
    }

    #[test]
    fn complete_aggregate_uses_architecture_selected_raw_layout() {
        let record = raw(
            RawNativeType::Named {
                namespace: "Tests".into(),
                name: "RECORD".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: Some(Box::new(RawNativeLayoutSet {
                    recursive: false,
                    variants: vec![RawNativeLayout {
                        architectures: 7,
                        kind: RawLayoutKind::Sequential,
                        packing: RawPacking::Default,
                        declared_size: Some(4),
                        fields: vec![RawNativeField {
                            name: "value".into(),
                            typ: raw(RawNativeType::U32, 0),
                            explicit_offset: Some(0),
                            fixed_count: None,
                            bitfield: false,
                            flexible_array: false,
                        }],
                        is_union: false,
                    }],
                })),
            },
            0,
        );
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![method(
                "UseRecord",
                3,
                vec![param("record", record, RawParamDirection::In)],
                raw(RawNativeType::Void, 0),
            )]),
            identity(),
        )
        .expect("aggregate companion");
        let js = output.js.as_deref().expect("aggregate JavaScript");

        assert!(js.contains("DynComRawStructLayout.fromDescriptor"));
        assert!(js.contains("\\\"kind\\\":\\\"u32\\\""));
        assert!(js.contains("\\\"offset\\\":0"));
        assert!(js.contains("\\\"x86\\\":"));
        assert!(js.contains("\\\"x64\\\":"));
        assert!(js.contains("\\\"arm64\\\":"));
        assert!(!js.contains("\\\"i686\\\":"));
        assert!(js.contains("_layout0.byValueType()"));
        assert!(
            output
                .dts
                .as_deref()
                .expect("aggregate declarations")
                .contains("useRecord(record: DynWinRtValue): void")
        );
    }

    #[test]
    fn native_width_scalars_use_target_width_bigint_conversions() {
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![
                method(
                    "RoundTripSigned",
                    3,
                    vec![param(
                        "value",
                        raw(RawNativeType::ISize, 0),
                        RawParamDirection::In,
                    )],
                    raw(RawNativeType::ISize, 0),
                ),
                method(
                    "RoundTripUnsigned",
                    4,
                    vec![param(
                        "value",
                        raw(RawNativeType::USize, 0),
                        RawParamDirection::In,
                    )],
                    raw(RawNativeType::USize, 0),
                ),
                method(
                    "WriteSigned",
                    5,
                    vec![param(
                        "value",
                        raw(RawNativeType::ISize, 1),
                        RawParamDirection::Out,
                    )],
                    raw(RawNativeType::Void, 0),
                ),
            ]),
            identity(),
        )
        .expect("native-width companion");
        let js = output.js.as_deref().expect("native-width JavaScript");
        let dts = output.dts.as_deref().expect("native-width declarations");

        assert!(js.contains(
            "new DynComMethodSig().addIn(DynCom.isizeType()).returns(DynCom.isizeType())"
        ));
        assert!(js.contains(
            "new DynComMethodSig().addIn(DynCom.usizeType()).returns(DynCom.usizeType())"
        ));
        assert!(js.contains("[DynCom.isize(value)]"));
        assert!(js.contains("[DynCom.usize(value)]"));
        assert!(js.contains("return DynCom.toIsizeBigint(_out[0])"));
        assert!(js.contains("return DynCom.toUsizeBigint(_out[0])"));
        assert!(js.contains("new DynComMethodSig().addIn(DynCom.pointerType()).returnsVoid()"));
        assert!(js.contains("_rawPointer(value, 'value')"));
        assert!(dts.contains("roundTripSigned(value: bigint): bigint"));
        assert!(dts.contains("roundTripUnsigned(value: bigint): bigint"));
        assert!(dts.contains("writeSigned(value: DynComRawMemory | DynComRawPointer): void"));
        assert!(!js.contains("DynCom.toI64Bigint(_out[0])"));
        assert!(!js.contains("DynCom.toU64Bigint(_out[0])"));
    }

    #[test]
    fn direct_void_pointer_and_handle_returns_classify_as_direct_return_outputs() {
        let hresult_pointer = raw(
            RawNativeType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: "HRESULT".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            1,
        );
        let hwnd = raw(
            RawNativeType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: "HWND".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            0,
        );
        let meta = interface(vec![
            method(
                "GetBufferPointer",
                3,
                Vec::new(),
                raw(RawNativeType::Void, 1),
            ),
            method("GetStatusPointer", 4, Vec::new(), hresult_pointer),
            method("GetHwnd", 5, Vec::new(), hwnd),
        ]);
        let plan = plan_unsafe_interface_with_metadata(&meta, &identity()).unwrap();
        assert_eq!(plan.raw_fallback_param_count(), 0);
        assert_eq!(plan.raw_fallback_method_count(), 0);
        for (idx, expected_handle) in [(0, false), (1, false), (2, true)] {
            let exec = plan.methods[idx].executable.as_ref().unwrap();
            let out_idx = exec.direct_return_output.expect("direct return output");
            assert_eq!(
                exec.outputs[out_idx].source,
                UnsafeOutputSource::DirectReturn
            );
            assert_eq!(
                matches!(exec.outputs[out_idx].kind, UnsafeOutputKind::Handle { .. }),
                expected_handle
            );
        }

        let output = render_unsafe_interface_plan(&plan).expect("direct return companion");
        let js = output.js.as_deref().unwrap();
        let dts = output.dts.as_deref().unwrap();

        assert!(js.contains("returns(DynCom.pointerType())"));
        assert!(js.contains("DynComRawPointer.fromAddress(DynCom.asPointerBigint(_out[0]))"));
        assert!(!js.contains("returnsVoid()"));
        assert!(dts.contains("getBufferPointer<T0>(returnOutput: UnsafePointerOutput<T0>): T0"));
        assert!(dts.contains("getStatusPointer<T0>(returnOutput: UnsafePointerOutput<T0>): T0"));
        assert!(dts.contains("getHwnd<T0>(returnOutput: UnsafeHandleOutput<T0>): T0"));
        assert!(output.support.methods.iter().all(|m| {
            m.strategy_requirements
                .iter()
                .all(|req| req.strategy != "UnsafeRawCall")
        }));
    }

    #[test]
    fn pwstr_pointer_output_and_handle_output_and_safearray_output_classify_without_raw_fallback() {
        let pwstr_out = RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.Foundation".into(),
                name: "PWSTR".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            underlying: Some(Box::new(raw(RawNativeType::Char16, 1))),
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        let hdc_layout = RawNativeLayoutSet {
            recursive: false,
            variants: vec![RawNativeLayout {
                architectures: 0b111,
                kind: RawLayoutKind::Sequential,
                packing: RawPacking::Default,
                declared_size: None,
                fields: vec![RawNativeField {
                    name: "Value".into(),
                    typ: raw(RawNativeType::Void, 1),
                    explicit_offset: None,
                    fixed_count: None,
                    bitfield: false,
                    flexible_array: false,
                }],
                is_union: false,
            }],
        };
        let hdc_out = RawComType {
            native_type: RawNativeType::Named {
                namespace: "Windows.Win32.Graphics.Gdi".into(),
                name: "HDC".into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: Some(Box::new(hdc_layout)),
            },
            underlying: Some(Box::new(raw(RawNativeType::Void, 1))),
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        let mut safearray_param = param(
            "ppsaValues",
            raw(
                RawNativeType::Named {
                    namespace: "Windows.Win32.System.Com".into(),
                    name: "SAFEARRAY".into(),
                    kind: RawNamedKind::Struct,
                    iid: None,
                    layout: None,
                },
                2,
            ),
            RawParamDirection::Out,
        );
        safearray_param.safe_array_evidence = Some(RawSafeArrayEvidence {
            declaring_namespace: "Tests",
            declaring_interface: "ITest",
            declaring_iid: "00000000-0000-0000-c000-000000000046",
            method_name: "GetVariantArray",
            vtable_index: 5,
            parameter_index: 0,
            parameter_name: "ppsaValues",
            element_vartype: RawSafeArrayVartype::Variant,
            element_iid: None,
            ownership: RawSafeArrayOwnership::OwnedOutput,
            raw_method_shape: "",
            reason: "test",
            citation: "test",
        });

        let meta = interface(vec![
            method(
                "GetName",
                3,
                vec![param("ppwszName", pwstr_out, RawParamDirection::Out)],
                raw(RawNativeType::Void, 0),
            ),
            method(
                "GetDC",
                4,
                vec![param("phdc", hdc_out, RawParamDirection::Out)],
                raw(RawNativeType::Void, 0),
            ),
            method(
                "GetVariantArray",
                5,
                vec![safearray_param],
                raw(RawNativeType::Void, 0),
            ),
        ]);
        let plan = plan_unsafe_interface_with_metadata(&meta, &identity()).unwrap();
        assert_eq!(plan.raw_fallback_param_count(), 0);
        assert_eq!(plan.raw_fallback_method_count(), 0);

        let get_name_exec = plan.methods[0].executable.as_ref().unwrap();
        assert!(matches!(
            get_name_exec.outputs[0].kind,
            UnsafeOutputKind::Pointer {
                is_safe_array: false,
                ..
            }
        ));

        let get_dc_exec = plan.methods[1].executable.as_ref().unwrap();
        assert!(
            !plan.methods[1]
                .reasons
                .iter()
                .any(|r| r == "nested_pointer_lifetime")
        );
        assert!(matches!(
            &get_dc_exec.outputs[0].kind,
            UnsafeOutputKind::Handle {
                handle_name,
                allowed_cleanups,
                ..
            } if handle_name == "HDC"
                && allowed_cleanups == &[
                    super::super::UnsafeHandleCleanupKind::Borrowed,
                    super::super::UnsafeHandleCleanupKind::Raw,
                ]
        ));

        let get_sa_exec = plan.methods[2].executable.as_ref().unwrap();
        assert!(matches!(
            &get_sa_exec.outputs[0].kind,
            UnsafeOutputKind::Pointer {
                is_safe_array: true,
                allowed_ownerships,
                ..
            } if allowed_ownerships == &[
                super::super::UnsafePointerOwnershipKind::SafeArray,
                super::super::UnsafePointerOwnershipKind::Borrowed,
                super::super::UnsafePointerOwnershipKind::Raw,
            ]
        ));

        let output = render_unsafe_interface_plan(&plan).unwrap();
        let dts = output.dts.as_deref().unwrap();
        assert!(dts.contains("getName<T0>(ppwszName: UnsafePointerOutput<T0>): T0"));
        assert!(dts.contains("getDC<T0>(phdc: UnsafeHandleOutput<T0>): T0"));
        assert!(dts.contains("getVariantArray<T0>(ppsaValues: UnsafePointerOutput<T0>): T0"));
        assert!(output.support.methods.iter().all(|m| {
            m.strategy_requirements
                .iter()
                .all(|req| req.strategy != "UnsafeRawCall")
        }));
        let get_dc_req = &output.support.methods[1].strategy_requirements[0];
        assert_eq!(
            get_dc_req.allowed_modes.as_deref(),
            Some(&["borrowed".to_string(), "raw".to_string()][..])
        );
    }

    #[test]
    fn js_v1_allowed_modes_never_advertise_unimplemented_handle_factories() {
        let make_handle_out = |ns: &str, name: &str| RawComType {
            native_type: RawNativeType::Named {
                namespace: ns.into(),
                name: name.into(),
                kind: RawNamedKind::Struct,
                iid: None,
                layout: None,
            },
            underlying: Some(Box::new(raw(RawNativeType::Void, 1))),
            pointer_depth: 1,
            constness: RawConstness::Mutable,
        };
        let meta = interface(vec![
            method(
                "GetKey",
                3,
                vec![param(
                    "key",
                    make_handle_out("Windows.Win32.System.Registry", "HKEY"),
                    RawParamDirection::Out,
                )],
                raw(RawNativeType::Void, 0),
            ),
            method(
                "GetMenu",
                4,
                vec![param(
                    "menu",
                    make_handle_out("Windows.Win32.UI.WindowsAndMessaging", "HMENU"),
                    RawParamDirection::Out,
                )],
                raw(RawNativeType::Void, 0),
            ),
        ]);
        let output = generate_unsafe_interface_files_with_identity(&meta, identity()).unwrap();
        let js = output.js.as_deref().unwrap();
        assert!(!js.contains("regCloseKey"));
        assert!(!js.contains("destroyMenu"));
        for method in &output.support.methods {
            let modes = method.strategy_requirements[0]
                .allowed_modes
                .as_ref()
                .unwrap();
            assert_eq!(modes, &vec!["borrowed".to_string(), "raw".to_string()]);
            for mode in modes {
                assert!(JS_IMPLEMENTED_HANDLE_MODES.contains(&mode.as_str()));
            }
        }
    }

    #[test]
    fn manual_only_method_produces_an_executable_strategy_companion() {
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![method(
                "Allocate",
                3,
                vec![param(
                    "value",
                    raw(RawNativeType::Void, 2),
                    RawParamDirection::Out,
                )],
                raw(RawNativeType::I32, 0),
            )]),
            identity(),
        )
        .expect("manual unsafe projection");

        assert!(
            output
                .js
                .as_deref()
                .unwrap()
                .contains("UnsafePointerOutput")
        );
        assert!(
            output
                .dts
                .as_deref()
                .unwrap()
                .contains("allocate<T0>(value: UnsafePointerOutput<T0>): readonly [number, T0]",)
        );
        assert_eq!(output.metadata_complete_methods, 0);
        assert_eq!(output.manual_methods, 1);
        assert_eq!(output.support.methods[0].status, "raw_manual_contract");
        assert_eq!(
            output.support.methods[0].strategy_requirements[0].strategy,
            "UnsafePointerOutput"
        );
    }

    #[test]
    fn invalid_interface_identity_or_root_cannot_render_a_companion() {
        for iid in ["", "00000000-0000-0000-0000-000000000000"] {
            let mut meta = interface(vec![method(
                "GetValue",
                3,
                Vec::new(),
                raw(RawNativeType::I32, 0),
            )]);
            meta.interface.iid = iid.into();
            let output = generate_unsafe_interface_files_with_identity(&meta, identity()).unwrap();
            assert!(output.js.is_none());
            assert!(output.dts.is_none());
            assert_eq!(output.blocked_methods, 1);
            assert!(
                output.support.methods[0]
                    .reasons
                    .contains(&"missing_interface_iid".to_string())
            );
        }

        let mut meta = interface(vec![method(
            "GetValue",
            3,
            Vec::new(),
            raw(RawNativeType::I32, 0),
        )]);
        meta.is_iunknown_rooted = false;
        let output = generate_unsafe_interface_files_with_identity(&meta, identity()).unwrap();
        assert!(output.js.is_none());
        assert_eq!(output.support.root, "Unknown");
        assert!(
            output.support.methods[0]
                .reasons
                .contains(&"missing_interface_root".to_string())
        );
        assert!(
            output.support.methods[0]
                .reasons
                .contains(&"not_addressable".to_string())
        );
    }

    #[test]
    fn namespace_collisions_batch_and_sequential_orders_converge_to_deep_modules() {
        let build = |namespace: &str, iid: &str| {
            let mut meta = interface(vec![method(
                "GetValue",
                3,
                Vec::new(),
                raw(RawNativeType::I32, 0),
            )]);
            meta.interface.namespace = namespace.into();
            meta.interface.name = "IFoo".into();
            meta.interface.iid = iid.into();
            generate_unsafe_interface_files_with_identity(&meta, identity()).unwrap()
        };
        let first = build("Contoso.A", "10000000-0000-0000-c000-000000000046");
        let second = build("Contoso.B", "20000000-0000-0000-c000-000000000046");
        assert_eq!(first.class_name, "IFooUnsafe");
        assert_eq!(second.class_name, "IFooUnsafe");
        assert_eq!(first.module_path, "contoso/a/IFooUnsafe");
        assert_eq!(second.module_path, "contoso/b/IFooUnsafe");
        assert!(first.js.as_deref().unwrap().contains("class IFooUnsafe"));
        assert!(
            first
                .dts
                .as_deref()
                .unwrap()
                .contains("declare class IFooUnsafe")
        );

        let forward =
            render_unsafe_package_files(&[first.support.clone(), second.support.clone()]).unwrap();
        let reverse =
            render_unsafe_package_files(&[second.support.clone(), first.support.clone()]).unwrap();
        assert_eq!(forward, reverse);
        let index = &forward
            .iter()
            .find(|(path, _)| path == "unsafe/index.js")
            .unwrap()
            .1;
        assert!(!index.contains("IFooUnsafe"));
        let support = &forward
            .iter()
            .find(|(path, _)| path == "unsafe/support.json")
            .unwrap()
            .1;
        assert!(support.find("Contoso.A.IFoo").unwrap() < support.find("Contoso.B.IFoo").unwrap());

        let unique = render_unsafe_package_files(&[first.support]).unwrap();
        let cjs = &unique
            .iter()
            .find(|(path, _)| path == "unsafe/index.js")
            .unwrap()
            .1;
        let esm = &unique
            .iter()
            .find(|(path, _)| path == "unsafe/index.mjs")
            .unwrap()
            .1;
        let dts = &unique
            .iter()
            .find(|(path, _)| path == "unsafe/index.d.ts")
            .unwrap()
            .1;
        assert!(cjs.contains("require('./contoso/a/IFooUnsafe.js').IFooUnsafe"));
        assert!(esm.contains("export { IFooUnsafe } from './contoso/a/IFooUnsafe.js'"));
        assert_eq!(esm, dts);
    }

    #[test]
    fn windows_module_paths_reject_case_collisions_traversal_and_reserved_names() {
        for invalid in [
            "",
            "/absolute",
            "\\rooted",
            "C:/absolute",
            "Contoso//IFooUnsafe",
            "Contoso/./IFooUnsafe",
            "Contoso/../IFooUnsafe",
            "Contoso/IFooUnsafe.",
            "Contoso/IFooUnsafe ",
            "Contoso/CON",
            "Contoso/con.txt",
            "Contoso/COM1.js",
            "Contoso/LPT9.d.ts",
            "Contoso/NUL\0suffix",
        ] {
            assert!(
                windows_relative_path_key(invalid).is_err(),
                "accepted unsafe Windows path `{invalid}`"
            );
        }
        assert_eq!(
            windows_relative_path_key("Contoso/A/IFooUnsafe.js").unwrap(),
            "contoso/a/ifoounsafe.js"
        );

        let build = |namespace: &str, name: &str, iid: &str| {
            let mut meta = interface(vec![method(
                "GetValue",
                3,
                Vec::new(),
                raw(RawNativeType::I32, 0),
            )]);
            meta.interface.namespace = namespace.into();
            meta.interface.name = name.into();
            meta.interface.iid = iid.into();
            generate_unsafe_interface_files_with_identity(&meta, identity()).unwrap()
        };
        let upper = build("Contoso.A", "IFoo", "10000000-0000-0000-c000-000000000046");
        let lower_namespace = build("contoso.a", "IFoo", "20000000-0000-0000-c000-000000000046");
        assert!(
            render_unsafe_package_files(&[upper.support.clone(), lower_namespace.support])
                .unwrap_err()
                .contains("case-insensitive Windows path key")
        );
        let lower_type = build("Contoso.A", "ifoo", "30000000-0000-0000-c000-000000000046");
        assert!(
            render_unsafe_package_files(&[upper.support.clone(), lower_type.support])
                .unwrap_err()
                .contains("case-insensitive Windows path key")
        );

        let mut traversal = upper.support.clone();
        traversal.module_path = "../IFooUnsafe".into();
        assert!(
            render_unsafe_package_files(&[traversal])
                .unwrap_err()
                .contains("does not match derived path")
        );
        let mut suffix_collision = upper.support;
        suffix_collision.unsafe_class = "IFoo".into();
        assert!(
            render_unsafe_package_files(&[suffix_collision])
                .unwrap_err()
                .contains("does not match interface")
        );
        assert!(unsafe_module_path("Contoso.CON", "IFooUnsafe").is_err());
    }

    #[test]
    fn official_stage2_coverage_is_exact() {
        let Ok(winmd) = std::env::var("DYNWINRT_WIN32_WINMD") else {
            return;
        };
        let coverage = measure_stage2_coverage(&winmd).unwrap();
        println!("{}", serde_json::to_string(&coverage).unwrap());
        assert_eq!(coverage.x64_manual_interfaces, 1_426);
        assert_eq!(coverage.x64_manual_interfaces_with_executable_method, 1_422);
        assert_eq!(
            coverage.x64_manual_interfaces_with_executable_manual_method,
            1_421
        );
        assert_eq!(coverage.executable_manual_methods, 6_032);
        assert_eq!(coverage.remaining_manual_methods, 0);
        assert_eq!(coverage.runtime_blocked_methods, 1_161);
    }

    #[test]
    fn strategy_runtime_keeps_state_and_lifecycle_helpers_private() {
        let files = render_unsafe_runtime_files();
        let js = &files
            .iter()
            .find(|(path, _)| path == "unsafe/runtime.js")
            .unwrap()
            .1;
        let dts = &files
            .iter()
            .find(|(path, _)| path == "unsafe/runtime.d.ts")
            .unwrap()
            .1;
        assert!(js.contains("const outputState = new WeakMap()"));
        assert!(js.contains("function __prepareStrategy("));
        assert!(js.contains("function __prepareDirectOutput("));
        assert!(js.contains("function __finishDirectOutput("));
        assert!(js.contains("function __validateStrategySpans("));
        assert!(js.contains("const ownedFinalizer = new FinalizationRegistry("));
        assert!(js.contains("safeArray: pointer => DynComRawCleanup.safeArrayDestroy(pointer)"));
        assert!(!js.contains("__testRunOwnedFinalizer"));
        assert!(!js.contains("__testCreateOwnedPointer"));
        assert!(!dts.contains("prepare("));
        assert!(!dts.contains("finish("));
        assert!(!dts.contains("failure("));
        assert!(dts.contains("static safeArray("));
        assert!(dts.contains("takeFailurePointer(): DynComRawPointer"));
        assert!(dts.contains("private readonly __resultType: (value: T) => T"));

        let package = render_unsafe_package_files(&[]).unwrap();
        let index = &package
            .iter()
            .find(|(path, _)| path == "unsafe/index.js")
            .unwrap()
            .1;
        assert!(!index.contains("__prepareStrategy"));
        assert!(!index.contains("__runOwnedFinalizerForTest"));
    }

    #[test]
    fn interface_replacement_requires_exact_double_pointer_and_parameter_reason() {
        let build = |depth: usize| {
            let interface_value = raw(
                RawNativeType::Named {
                    namespace: "Tests".into(),
                    name: "IThing".into(),
                    kind: RawNamedKind::Interface,
                    iid: Some("30000000-0000-0000-c000-000000000046".into()),
                    layout: None,
                },
                depth,
            );
            generate_unsafe_interface_files_with_identity(
                &interface(vec![method(
                    "Replace",
                    3,
                    vec![
                        param("value", interface_value, RawParamDirection::InOut),
                        param(
                            "unrelated",
                            raw(RawNativeType::Void, 1),
                            RawParamDirection::In,
                        ),
                    ],
                    raw(RawNativeType::Void, 0),
                )]),
                identity(),
            )
            .unwrap()
        };
        let single = build(0);
        let double = build(1);
        let triple = build(2);
        let strategies = |output: &UnsafeGeneratedOutput| {
            output.support.methods[0]
                .strategy_requirements
                .iter()
                .filter(|requirement| requirement.parameter_index == Some(0))
                .map(|requirement| requirement.strategy.clone())
                .collect::<Vec<_>>()
        };
        assert!(!strategies(&single).contains(&"UnsafeInterfaceReplacement".into()));
        assert_eq!(strategies(&double), vec!["UnsafeInterfaceReplacement"]);
        assert!(!strategies(&triple).contains(&"UnsafeInterfaceReplacement".into()));
        assert!(
            single
                .js
                .as_deref()
                .unwrap()
                .contains("addIn(DynCom.interfaceType(")
        );
        assert!(
            double
                .js
                .as_deref()
                .unwrap()
                .contains("addIn(DynCom.pointerType())")
        );
        assert!(
            triple
                .js
                .as_deref()
                .unwrap()
                .contains("addIn(DynCom.pointerType())")
        );
    }

    #[test]
    fn missing_count_strategy_does_not_infect_unrelated_pointer_parameters() {
        let unrelated = raw(
            RawNativeType::Named {
                namespace: "Tests".into(),
                name: "IUnrelated".into(),
                kind: RawNamedKind::Interface,
                iid: Some("40000000-0000-0000-c000-000000000046".into()),
                layout: None,
            },
            0,
        );
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![method(
                "Copy",
                3,
                vec![
                    param(
                        "buffer",
                        raw(RawNativeType::Array(Box::new(raw(RawNativeType::U8, 0))), 0),
                        RawParamDirection::In,
                    ),
                    param("unrelated", unrelated, RawParamDirection::In),
                ],
                raw(RawNativeType::Void, 0),
            )]),
            identity(),
        )
        .unwrap();
        let requirements = &output.support.methods[0].strategy_requirements;
        assert_eq!(requirements.len(), 1);
        assert_eq!(requirements[0].parameter_index, Some(0));
        assert_eq!(requirements[0].strategy, "UnsafeCountedBuffer");
        assert!(output.dts.as_deref().unwrap().contains(
            "copy(buffer: UnsafeCountedBuffer, unrelated: DynWinRtValue | { readonly nativeValue: DynWinRtValue }): void"
        ));
    }

    #[test]
    fn writable_pointee_requirements_carry_direction_and_target_layouts() {
        let nested_layout = RawNativeLayoutSet {
            recursive: false,
            variants: vec![RawNativeLayout {
                architectures: 0b111,
                kind: RawLayoutKind::Sequential,
                packing: RawPacking::Default,
                declared_size: None,
                fields: vec![RawNativeField {
                    name: "pointer".into(),
                    typ: raw(RawNativeType::Void, 1),
                    explicit_offset: None,
                    fixed_count: None,
                    bitfield: false,
                    flexible_array: false,
                }],
                is_union: false,
            }],
        };
        let output = generate_unsafe_interface_files_with_identity(
            &interface(vec![method(
                "Write",
                3,
                vec![
                    param(
                        "known",
                        raw(
                            RawNativeType::Named {
                                namespace: "Tests".into(),
                                name: "Nested".into(),
                                kind: RawNamedKind::Struct,
                                iid: None,
                                layout: Some(Box::new(nested_layout)),
                            },
                            1,
                        ),
                        RawParamDirection::InOut,
                    ),
                    param(
                        "unknown",
                        raw(RawNativeType::Void, 1),
                        RawParamDirection::Out,
                    ),
                    param("actual", raw(RawNativeType::U32, 1), RawParamDirection::Out),
                ],
                raw(RawNativeType::Void, 0),
            )]),
            identity(),
        )
        .unwrap();
        let method = &output.support.methods[0];
        let known = method
            .strategy_requirements
            .iter()
            .find(|requirement| requirement.parameter_name.as_deref() == Some("known"))
            .unwrap();
        assert_eq!(known.strategy, "UnsafePointee");
        assert_eq!(known.direction.as_deref(), Some("inout"));
        assert_eq!(known.nullable, Some(false));
        let layouts = known.pointee_layouts.as_ref().unwrap();
        assert_eq!(layouts["x64"].as_ref().unwrap().size, 8);
        assert_eq!(layouts["x64"].as_ref().unwrap().alignment, 8);
        assert_eq!(layouts["i686"].as_ref().unwrap().size, 4);
        assert_eq!(layouts["arm64"].as_ref().unwrap().size, 8);

        let unknown = method
            .strategy_requirements
            .iter()
            .find(|requirement| requirement.parameter_name.as_deref() == Some("unknown"))
            .unwrap();
        assert_eq!(unknown.strategy, "UnsafePointee");
        assert_eq!(unknown.direction.as_deref(), Some("out"));
        assert!(
            unknown
                .pointee_layouts
                .as_ref()
                .unwrap()
                .values()
                .all(Option::is_none)
        );

        let js = output.js.as_deref().unwrap();
        assert!(js.contains("__prepareStrategy(known, 'UnsafePointee'"));
        assert!(js.contains("__prepareWritableStorage(actual, 'actual'"));
        assert!(js.contains("\"direction\":\"inout\""));
        assert!(js.contains("\"size\":8"));
    }
}
