// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{BTreeMap, BTreeSet};

use crate::win32_contracts::{AggregateContract, FieldContract, FunctionPolicy, Registry};
use crate::win32_metadata::{
    RawApis, RawArchitectures, RawBaseType, RawBufferSize, RawCallingConvention, RawDirection,
    RawFunction, RawLayoutKind, RawNamedKind, RawNativeLayout, RawNativeLayoutSet, RawPacking,
    RawScalar, RawStatusSemantics, RawStringEncoding, RawType,
};

use super::shared::ir::{
    AbiType, BufferContract, CallContract, CallingConvention, Cleanup, Condition, Constness,
    Direction, EnumDefinition, EnumMember, EnumUnderlying, FunctionContract, InputPredicate,
    NativeAggregateKind, NativeArchitectureLayout, NativeField, NativeFieldType, NativeLayout,
    NativeScalar, OmissionCode as Code, OmittedFunction, OutputAction, ParameterContract,
    ResourceEffect, ResultOwnership, ResultPolicy, ResultTarget, Scalar, StringEncoding,
    SuccessRule, ValueType,
};

#[derive(Debug)]
pub(super) struct Rejection {
    code: Code,
    pub(super) reason: String,
}

impl Code {
    pub(super) fn reject(self, reason: impl Into<String>) -> Rejection {
        Rejection {
            code: self,
            reason: reason.into(),
        }
    }
}

impl Rejection {
    pub(super) fn omit(self, identity: String) -> OmittedFunction {
        OmittedFunction {
            identity,
            code: self.code,
            reason: self.reason,
        }
    }
}

// Contract evidence and structural validation helpers return plain diagnostics.
impl From<String> for Rejection {
    fn from(reason: String) -> Self {
        Code::ContractValidation.reject(reason)
    }
}

impl From<&str> for Rejection {
    fn from(reason: &str) -> Self {
        Code::ContractValidation.reject(reason)
    }
}

pub(super) fn validate_enumeration(raw: &RawFunction) -> Option<super::shared::ir::Enumeration> {
    use super::shared::ir::{Enumeration, EnumerationKind};
    use crate::win32_contracts::FunctionEffect;
    use crate::win32_metadata::RawConstness;

    let registry = Registry::builtin().ok()?;
    let [
        FunctionEffect::SynchronousEnumeration {
            operation,
            callback,
            context,
        },
    ] = registry.function_entry(raw)?.contracts.as_slice()
    else {
        return None;
    };
    // The pinned file hash covers the delegate Invoke signatures as well as
    // the import. Never accept a same-named delegate from another metadata set.
    registry.function_policy(raw).ok()?;
    let params = &raw.parameters;
    let monitors = *operation == EnumerationKind::DisplayMonitors;
    let (namespace, delegate) = if monitors {
        ("Windows.Win32.Graphics.Gdi", "MONITORENUMPROC")
    } else {
        ("Windows.Win32.UI.WindowsAndMessaging", "WNDENUMPROC")
    };
    if raw.namespace != namespace
        || raw.calling_convention != RawCallingConvention::System
        || raw.variadic
        || raw.return_type.pointer_depth != 0
        || !matches!(raw.return_type.base, RawBaseType::Scalar(RawScalar::Bool32))
        || !matches!(&params[*callback].typ.base, RawBaseType::Named { namespace: ns, name, kind: RawNamedKind::FunctionPointer } if ns == namespace && name == delegate)
        || !matches!(
            params[*context].typ.base,
            RawBaseType::Scalar(RawScalar::NativeIsize)
        )
        || params.iter().enumerate().any(|(i, p)| {
            p.direction != RawDirection::In
                || p.typ.pointer_depth != u8::from(monitors && i == 1)
                || p.nullable != (i < *callback && *operation != EnumerationKind::ThreadWindows)
        })
    {
        return None;
    }
    let handle = |ns: &str, alias: &str| {
        matches!(&params[0].typ.base,
        RawBaseType::Named { namespace, name, kind: RawNamedKind::Handle { .. } }
        if namespace == ns && name == alias)
    };
    let rect = match operation {
        EnumerationKind::Windows => None,
        EnumerationKind::ChildWindows if handle("Windows.Win32.Foundation", "HWND") => None,
        EnumerationKind::ThreadWindows
            if matches!(params[0].typ.base, RawBaseType::Scalar(RawScalar::U32)) =>
        {
            None
        }
        EnumerationKind::DisplayMonitors if handle(namespace, "HDC") => {
            let RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            } = &params[1].typ.base
            else {
                return None;
            };
            // The pinned signature encodes [in, optional] RECT* without
            // ConstAttribute. Winuser.h specifies LPCRECT; pass a local copy.
            if namespace != "Windows.Win32.Foundation"
                || name != "RECT"
                || params[1].typ.constness != RawConstness::Mutable
            {
                return None;
            }
            Some(validate_native_layout(namespace, name, layout).ok()?)
        }
        _ => return None,
    };
    Some(Enumeration {
        name: raw.name.clone(),
        kind: *operation,
        rect,
    })
}

pub(super) fn validate_apis(raw: &RawApis) -> (Vec<FunctionContract>, Vec<OmittedFunction>) {
    let name_counts =
        raw.functions
            .iter()
            .fold(BTreeMap::<&str, usize>::new(), |mut counts, function| {
                *counts.entry(&function.name).or_default() += 1;
                counts
            });
    let mut enum_namespaces = BTreeMap::<String, BTreeSet<String>>::new();
    for function in &raw.functions {
        if let Ok(definitions) = enum_definitions(function) {
            for definition in definitions {
                enum_namespaces
                    .entry(definition.name)
                    .or_default()
                    .insert(definition.namespace);
            }
        }
    }
    let ambiguous_enums = enum_namespaces
        .into_iter()
        .filter_map(|(name, namespaces)| (namespaces.len() > 1).then_some(name))
        .collect::<BTreeSet<_>>();
    let mut functions = Vec::new();
    let mut omitted = Vec::new();
    for function in &raw.functions {
        let result = if name_counts
            .get(function.name.as_str())
            .copied()
            .unwrap_or(0)
            > 1
        {
            Err(Code::MetadataCollision
                .reject("unresolved metadata overload or architecture collision"))
        } else if enum_definitions(function).is_ok_and(|definitions| {
            definitions
                .iter()
                .any(|definition| ambiguous_enums.contains(&definition.name))
        }) {
            Err(Code::EnumCollision
                .reject("referenced enum simple name is ambiguous across namespaces"))
        } else {
            validate_function(function)
        };
        match result {
            Ok(function) => functions.push(function),
            Err(error) => omitted.push(error.omit(format!(
                "{}.{}::{}",
                function.namespace, function.container, function.name
            ))),
        }
    }
    (functions, omitted)
}

pub(super) fn validate_function(raw: &RawFunction) -> Result<FunctionContract, Rejection> {
    let policy = Registry::builtin()?
        .function_policy(raw)
        .map_err(|e| Code::FunctionPolicy.reject(e))?;
    validate_function_with_policy(raw, &policy)
}

pub(super) fn validate_function_with_policy(
    raw: &RawFunction,
    policy: &FunctionPolicy<'_>,
) -> Result<FunctionContract, Rejection> {
    if policy.require_explicit_function_contract && policy.entry.is_none() {
        return Err(Code::ExplicitFunctionContract.reject(format!(
            "explicit audited function contract required for un-SAL-annotated domain `{}`",
            raw.namespace
        )));
    }
    let expanded = policy
        .apply_buffers(raw)
        .map_err(|e| Code::BufferContract.reject(e))?;
    let raw = &expanded;
    let factory = policy.com_factory(raw)?;
    let calling_convention = match raw.calling_convention {
        RawCallingConvention::System => CallingConvention::System,
        RawCallingConvention::Cdecl => CallingConvention::Cdecl,
        RawCallingConvention::Unsupported => {
            return Err(Code::CallingConvention.reject("unsupported native calling convention"));
        }
    };
    if raw.variadic {
        return Err(Code::Variadic.reject("variadic flat Win32 exports are unsupported"));
    }
    if !raw.architectures.x64 || !raw.architectures.arm64 {
        return Err(
            Code::ArchitecturePolicy.reject("export is not available on both x64 and ARM64")
        );
    }
    validate_module(&raw.dll).map_err(|e| Code::ModulePolicy.reject(e))?;
    let subsystem = policy.subsystem;
    if raw.entry_point.is_empty() || raw.entry_point.as_bytes().contains(&0) {
        return Err("entry point is empty or contains NUL".into());
    }

    let (return_type, mut return_abi, return_cleanup) = map_return(raw, &policy)?;
    let return_status = policy.return_status().unwrap_or(raw.return_status);
    let return_aggregate = match &return_type {
        Some(ValueType::NativeStruct { layout }) => {
            return_abi = None;
            Some(layout.clone())
        }
        _ => None,
    };
    let mut parameters = raw
        .parameters
        .iter()
        .enumerate()
        .map(|(parameter_index, parameter)| {
            if parameter.reserved && parameter.direction != RawDirection::In {
                return Err(Code::ReservedParameter.reject(format!(
                    "reserved parameter `{}` must be input-only",
                    parameter.name
                )));
            }
            let buffer = parameter
                .buffer
                .as_ref()
                .map(|buffer| -> Result<BufferContract, Rejection> {
                    if parameter.direction != RawDirection::In
                        && buffer.element.pointer_depth == 0
                        && matches!(
                            buffer.element.base,
                            RawBaseType::Named {
                                kind: RawNamedKind::Handle { .. },
                                ..
                            }
                        )
                    {
                        return Err(Code::WritableHandleArray.reject(format!(
                            "writable handle array `{}` requires an element ownership and cleanup contract",
                            parameter.name
                        )));
                    }
                    let (element_size, element_alignment) = match buffer.size {
                        RawBufferSize::ByteCountParam(_)
                            if parameter.typ.pointer_depth == 1
                                || (parameter.typ.pointer_depth == 0
                                    && matches!(
                                        parameter.typ.base,
                                        RawBaseType::Named {
                                            kind: RawNamedKind::DataPointer
                                                | RawNamedKind::StringPointer { .. },
                                            ..
                                        }
                                    )) =>
                        {
                            let alignment = map_buffer_element(&buffer.element)
                                .map(|(_, alignment)| alignment)
                                .unwrap_or(8);
                            (1, alignment)
                        }
                        RawBufferSize::ByteCountParam(_) => {
                            return Err(Code::BufferContract.reject(
                                "byte-sized native buffer does not have one data indirection"
                            ));
                        }
                        _ => map_buffer_element(&buffer.element)?,
                    };
                    let (count_parameter, constant_count, count_is_bytes) = match buffer.size {
                        RawBufferSize::ElementCountParam(index) => (Some(index), None, false),
                        RawBufferSize::ByteCountParam(index) => (Some(index), None, true),
                        RawBufferSize::Constant(count) => (None, Some(count), false),
                        RawBufferSize::Unknown => {
                            return Err(Code::BufferContract.reject("native buffer has no complete size contract"));
                        }
                    };
                    Ok(BufferContract {
                        count_parameter,
                        constant_count,
                        count_is_bytes,
                        element_size,
                        element_alignment,
                    })
                })
                .transpose()?;
            let reserved_pointer = parameter.reserved
                && (parameter.typ.pointer_depth > 0
                    || matches!(
                        parameter.typ.base,
                        RawBaseType::Named {
                            kind:
                                RawNamedKind::DataPointer
                                | RawNamedKind::StringPointer { .. }
                                | RawNamedKind::FunctionPointer
                                | RawNamedKind::ComInterface { .. },
                            ..
                        }
                    ));
            let nullable_void = parameter.nullable
                && buffer.is_none()
                && parameter.direction == RawDirection::In
                && parameter.typ.pointer_depth == 1
                && matches!(parameter.typ.base, RawBaseType::Void);
            let forced_null_pointer = if policy.null_pointer_only(parameter_index) {
                if !crate::win32_contracts::supports_null_only(raw, parameter_index) {
                    return Err(Code::ContractValidation.reject(format!(
                        "null-pointer-only evidence conflicts with native parameter `{}`",
                        parameter.name
                    )));
                }
                true
            } else {
                false
            };
            let mut effective_direction = map_direction(parameter.direction);
            let mut effective_pointer_depth = parameter.typ.pointer_depth;
            let (typ, abi, mut cleanup) = if nullable_void || forced_null_pointer {
                effective_direction = Direction::In;
                (ValueType::NullPointer, AbiType::Pointer, Cleanup::None)
            } else if buffer.is_some() || reserved_pointer {
                (
                    ValueType::DataPointer,
                    AbiType::Pointer,
                    if reserved_pointer {
                        Cleanup::None
                    } else {
                        parameter
                            .free_with
                            .as_deref()
                            .map(parse_cleanup)
                            .transpose()?
                            .unwrap_or(Cleanup::None)
                    },
                )
            } else if let RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::OpaquePointerHandle,
            } = &parameter.typ.base
            {
                match parameter.typ.pointer_depth {
                    0 => {
                        return Err(Code::ByValueAggregate.reject(format!(
                            "opaque marker struct `{namespace}.{name}` cannot be passed by value"
                        )));
                    }
                    1 => {
                        if !matches!(parameter.direction, RawDirection::In | RawDirection::InOut) {
                            return Err(Code::HandlePointerDepth.reject(format!(
                                "opaque pointer handle `{}` at pointer depth 1 must be a borrowed input",
                                parameter.name
                            )));
                        }
                        effective_direction = Direction::In;
                        effective_pointer_depth = 0;
                        (
                            ValueType::Handle {
                                namespace: namespace.clone(),
                                name: name.clone(),
                            },
                            AbiType::Handle,
                            Cleanup::None,
                        )
                    }
                    2 => {
                        if !matches!(parameter.direction, RawDirection::Out | RawDirection::InOut) {
                            return Err(Code::HandlePointerDepth.reject(format!(
                                "opaque pointer handle `{}` at pointer depth 2 requires an output contract",
                                parameter.name
                            )));
                        }
                        let owned_cleanup = policy.output_cleanup(parameter_index).ok_or_else(|| {
                            Code::MissingHandleOutOwnership.reject(format!(
                                "opaque pointer handle output `{}` has no function-specific ownership and cleanup contract",
                                parameter.name
                            ))
                        })?;
                        if !compatible_handle_cleanup(&parameter.typ, owned_cleanup) {
                            return Err(Code::Cleanup.reject(format!(
                                "ownership evidence conflicts with opaque pointer handle cleanup for `{}`",
                                parameter.name
                            )));
                        }
                        if return_status == RawStatusSemantics::None
                            && !policy.result_contracts().any(|contract| {
                                contract.target
                                    == ResultTarget::Parameter {
                                        index: parameter_index,
                                    }
                            })
                        {
                            return Err(Code::ContractValidation.reject(format!(
                                "opaque pointer handle output `{}` requires status-checked success or an explicit result contract",
                                parameter.name
                            )));
                        }
                        effective_direction = Direction::Out;
                        effective_pointer_depth = 1;
                        (
                            ValueType::Handle {
                                namespace: namespace.clone(),
                                name: name.clone(),
                            },
                            AbiType::Handle,
                            owned_cleanup,
                        )
                    }
                    depth => {
                        return Err(Code::HandlePointerDepth.reject(format!(
                            "unsupported opaque pointer handle {namespace}.{name} pointer depth {depth}"
                        )));
                    }
                }
            } else if let RawBaseType::Named {
                kind: RawNamedKind::StringPointer { encoding },
                ..
            } = &parameter.typ.base
                && parameter.typ.pointer_depth == 1
                && parameter.direction == RawDirection::Out
            {
                let metadata_cleanup = parameter
                    .free_with
                    .as_deref()
                    .map(parse_cleanup)
                    .transpose()?;
                let policy_cleanup = policy.output_cleanup(parameter_index);
                let owned_cleanup = match (metadata_cleanup, policy_cleanup) {
                    (Some(meta), Some(evidence)) if meta != evidence => {
                        return Err(Code::Cleanup.reject(format!(
                            "string output `{}` cleanup evidence conflicts with FreeWith metadata",
                            parameter.name
                        )));
                    }
                    (Some(cleanup), _) | (None, Some(cleanup)) => cleanup,
                    (None, None) => {
                        return Err(Code::MissingStringOutOwnership.reject(format!(
                            "owned string output `{}` requires FreeWith(CoTaskMemFree/LocalFree) or function-specific cleanup evidence",
                            parameter.name
                        )));
                    }
                };
                if !matches!(owned_cleanup, Cleanup::CoTaskMemFree | Cleanup::LocalFree) {
                    return Err(Code::Cleanup.reject(format!(
                        "owned string output `{}` only supports CoTaskMemFree or LocalFree cleanup",
                        parameter.name
                    )));
                }
                let (enc, abi) = match encoding {
                    RawStringEncoding::Utf16 => (StringEncoding::Wide, AbiType::OwnedWideString),
                    RawStringEncoding::Ansi => (StringEncoding::Ansi, AbiType::OwnedAnsiString),
                };
                (ValueType::OwnedStringOut(enc), abi, owned_cleanup)
            } else if let Some(factory) = factory.filter(|f| f.output == parameter_index) {
                // As for a typed interface out, one indirection is the COM reference itself.
                effective_pointer_depth = 1;
                (
                    ValueType::ComInterface {
                        name: factory.interface.into(),
                        iid: format!("{:032x}", u128::from_be_bytes(factory.iid)),
                    },
                    AbiType::Pointer,
                    Cleanup::None,
                )
            } else if let RawBaseType::Named {
                name,
                kind: RawNamedKind::ComInterface { iid },
                ..
            } = &parameter.typ.base
                && parameter.direction == RawDirection::Out
                && parameter.typ.pointer_depth == 1
                && parameter.typ.constness == crate::win32_metadata::RawConstness::Mutable
                && !parameter.nullable
                && parameter.free_with.is_none()
                && raw.return_status == RawStatusSemantics::SignedNonNegativeIsSuccess
                && policy.entry.is_some()
            {
                (
                    ValueType::ComInterface {
                        name: name.clone(),
                        iid: iid.clone(),
                    },
                    AbiType::Pointer,
                    Cleanup::None,
                )
            } else {
                map_parameter_type(
                    &parameter.typ,
                    parameter.direction,
                    parameter.free_with.as_deref(),
                )?
            };
            if matches!(&typ, ValueType::Handle { .. })
                && effective_pointer_depth == 1
                && matches!(effective_direction, Direction::Out | Direction::InOut)
            {
                if cleanup == Cleanup::None {
                    cleanup = policy.output_cleanup(parameter_index).ok_or_else(|| {
                        Code::MissingHandleOutOwnership.reject(format!(
                            "handle output `{}` has no function-specific ownership and cleanup contract",
                            parameter.name
                        ))
                    })?;
                }
                if effective_direction == Direction::InOut {
                    return Err(Code::ContractValidation.reject(format!(
                        "owning InOut handle `{}` is unsupported until replacement ownership is modeled",
                        parameter.name
                    )));
                }
            }
            let raw_handle_input = policy.raw_handle_input(parameter_index);
            let mut resource_cleanup = if raw_handle_input {
                Cleanup::None
            } else {
                handle_resource_cleanup(&parameter.typ)
            };
            if cleanup != Cleanup::None
                && matches!(&typ, ValueType::Handle { .. })
                && !compatible_handle_cleanup(&parameter.typ, cleanup)
            {
                return Err(Code::Cleanup.reject(format!(
                    "ownership evidence conflicts with native cleanup for `{}`",
                    parameter.name
                )));
            }
            if let Some(expected) = policy.borrowed_resource_input(parameter_index) {
                if effective_direction == Direction::Out
                    || effective_pointer_depth != 0
                    || !matches!(typ, ValueType::Handle { .. })
                    || !compatible_handle_cleanup(&parameter.typ, expected)
                {
                    return Err(Code::ContractValidation.reject(format!(
                        "resource input evidence conflicts with native handle `{}`",
                        parameter.name
                    )));
                }
                resource_cleanup = expected;
            }
            let consumes_resource = if let Some(expected) = policy.consumed_input(parameter_index) {
                if effective_direction == Direction::Out
                    || effective_pointer_depth != 0
                    || !matches!(typ, ValueType::Handle { .. })
                    || !compatible_handle_cleanup(&parameter.typ, expected)
                {
                    return Err(Code::ContractValidation.reject(format!(
                        "consuming evidence conflicts with native handle `{}`",
                        parameter.name
                    )));
                }
                resource_cleanup = expected;
                true
            } else {
                false
            };
            let supported_double_null = matches!(
                (&typ, effective_direction),
                (ValueType::StringPointer(_), Direction::In)
                    | (ValueType::DataPointer, Direction::Out)
            ) && (matches!(&typ, ValueType::StringPointer(_)) || buffer.is_some());
            if parameter.null_null_terminated && !supported_double_null {
                return Err(Code::DoubleNulString.reject(format!(
                    "NullNullTerminated parameter `{}` must be an input string pointer or an explicit output buffer",
                    parameter.name
                )));
            }
            Ok(ParameterContract {
                name: parameter.name.clone(),
                native_name: raw_native_name(&parameter.typ),
                nullable: !consumes_resource
                    && (parameter.nullable || reserved_pointer)
                    && matches!(
                        &typ,
                        ValueType::Handle { .. }
                            | ValueType::DataPointer
                            | ValueType::StringPointer(_)
                            | ValueType::FunctionPointer
                            | ValueType::NativeStructPointer { .. }
                            | ValueType::NativeUnionPointer { .. }
                            | ValueType::ScalarPointer { .. }
                            | ValueType::GuidPointer
                            | ValueType::NullPointer
                            | ValueType::ComInterface { .. }
                            | ValueType::StringPointerPointer(_)
                            | ValueType::OwnedStringOut(_)
                    ),
                typ,
                abi,
                pointer_depth: effective_pointer_depth,
                constness: map_constness(parameter.typ.constness),
                direction: effective_direction,
                reserved: parameter.reserved,
                null_null_terminated: parameter.null_null_terminated,
                cleanup,
                raw_handle_input,
                call_scoped_com_input: policy.call_scoped_com_input(parameter_index),
                fixed_iid: factory.filter(|f| f.input == parameter_index).map(|f| f.iid),
                consumes_resource,
                resource_cleanup,
                buffer,
            })
        })
        .collect::<Result<Vec<_>, Rejection>>()?;

    for (index, parameter) in parameters.iter_mut().enumerate() {
        if policy.mutable_string(index) {
            if !matches!(parameter.typ, ValueType::StringPointer(_)) {
                return Err("mutable-string evidence requires a native string pointer".into());
            }
            parameter.direction = Direction::In;
        }
    }
    validate_buffers(&parameters)?;
    if let Some(parameter) = parameters.iter().find(|parameter| {
        parameter.pointer_depth == 0
            && parameter.direction == Direction::Out
            && parameter.buffer.is_none()
            && matches!(
                parameter.typ,
                ValueType::Scalar(_) | ValueType::Enum { .. } | ValueType::Handle { .. }
            )
    }) {
        return Err(Code::ContractValidation.reject(format!(
            "by-value parameter `{}` cannot use an output-only contract",
            parameter.name
        )));
    }
    let enums = enum_definitions(raw)?;
    let success_rule = match return_status {
        RawStatusSemantics::ZeroIsSuccess => SuccessRule::ReturnZero,
        RawStatusSemantics::SignedNonNegativeIsSuccess => SuccessRule::SignedNonNegative,
        RawStatusSemantics::None
            if matches!(&return_type, Some(ValueType::Scalar(Scalar::Bool32))) =>
        {
            SuccessRule::ReturnNonZero
        }
        RawStatusSemantics::None
            if return_cleanup == Cleanup::CloseSocket
                && matches!(&return_type, Some(ValueType::Handle { .. })) =>
        {
            SuccessRule::ReturnValidSocket
        }
        RawStatusSemantics::None
            if return_cleanup != Cleanup::None
                && matches!(&return_type, Some(ValueType::Handle { .. })) =>
        {
            SuccessRule::ReturnValidHandle
        }
        RawStatusSemantics::None if return_cleanup != Cleanup::None => SuccessRule::ReturnNonNull,
        RawStatusSemantics::None => SuccessRule::Always,
    };

    let contract = FunctionContract {
        namespace: raw.namespace.clone(),
        container: raw.container.clone(),
        name: raw.name.clone(),
        dll: raw.dll.clone(),
        entry_point: raw.entry_point.clone(),
        parameters,
        return_type,
        return_abi,
        return_aggregate,
        return_native_name: raw_native_name(&raw.return_type),
        return_pointer_depth: raw.return_type.pointer_depth,
        return_constness: map_constness(raw.return_type.constness),
        return_cleanup,
        return_is_status: return_status != RawStatusSemantics::None,
        success_rule,
        capture_last_error: raw.supports_last_error,
        calling_convention,
        subsystem,
        enums,
        call_contract: policy.call_contract(),
        result_contracts: policy.result_contracts().cloned().collect(),
    };
    validate_call_contract(&contract)?;
    Ok(contract)
}

pub(super) fn validate_call_contract(function: &FunctionContract) -> Result<(), Rejection> {
    for (parameter_index, parameter) in function.parameters.iter().enumerate() {
        if matches!(parameter.typ, ValueType::ComInterface { .. })
            && parameter.direction != Direction::In
        {
            let target = ResultTarget::Parameter {
                index: parameter_index,
            };
            let result = function
                .result_contracts
                .iter()
                .find(|r| r.target == target)
                .or_else(|| function.call_contract.result(target));
            if parameter.direction != Direction::Out
                || parameter.pointer_depth != 1
                || parameter.abi != AbiType::Pointer
                || parameter.cleanup != Cleanup::None
                || function.success_rule != SuccessRule::SignedNonNegative
                || !matches!(
                    result.map(|r| r.on_success),
                    Some(ResultPolicy::Defined {
                        ownership: ResultOwnership::OwnedCom { .. },
                        ..
                    })
                )
            {
                return Err(Code::ComInterfaceParam
                    .reject("unsupported COM interface output without fixed-IID ownership"));
            }
        }
        if let ValueType::NativeStructPointer { layout }
        | ValueType::NativeUnionPointer { layout }
        | ValueType::NativeStruct { layout } = &parameter.typ
        {
            validate_native_result_layout(layout)?;
            if matches!(parameter.typ, ValueType::NativeStructPointer { .. })
                && parameter.direction != Direction::In
                && layout.require_explicit_output_contract
            {
                for field_index in 0..layout.output_fields.len() {
                    let target = ResultTarget::AggregateField {
                        parameter: parameter_index,
                        field: field_index,
                    };
                    let has_explicit = function
                        .result_contracts
                        .iter()
                        .chain(&function.call_contract.results)
                        .any(|result| result.target == target);
                    if !has_explicit {
                        return Err(Code::AggregateOutput.reject(format!(
                            "aggregate output `{}` ({}) requires an explicit function-level result ownership contract",
                            parameter.name, layout.name
                        )));
                    }
                }
            }
        }
    }
    let contract = &function.call_contract;
    contract
        .validate_structure()
        .map_err(|error| error.to_string())?;
    CallContract::current(function.result_contracts.clone(), Vec::new())
        .validate_structure()
        .map_err(|error| error.to_string())?;
    for rule in &contract.outputs {
        let target = ResultTarget::Parameter {
            index: rule.parameter,
        };
        validate_result_target(function, target)?;
        validate_condition_metadata(function, &rule.when)?;
        if let OutputAction::AliasInput { parameter: index } = rule.action {
            if native_parameter(function, rule.parameter)?.cleanup == Cleanup::None {
                return Err(
                    "win32.contract-shape-conflict: legacy alias requires an owned handle output"
                        .into(),
                );
            }
            validate_result_ownership(
                function,
                target,
                ResultOwnership::AliasInput { parameter: index },
            )?;
        }
    }
    for result in contract.results.iter().chain(&function.result_contracts) {
        validate_result_target(function, result.target)?;
        for policy in result.policies() {
            if let ResultPolicy::Defined { ownership, .. } = policy {
                validate_result_ownership(function, result.target, *ownership)?;
            }
        }
        for case in &result.overrides {
            validate_condition_metadata(function, &case.when)?;
        }
    }
    for effect in &contract.resource_effects {
        match *effect {
            ResourceEffect::RetainParent {
                parent_parameter,
                output_parameter,
            } => {
                let parent = native_parameter(function, parent_parameter)?;
                let output = native_parameter(function, output_parameter)?;
                if parent.nullable
                    || parent.direction != Direction::In
                    || parent.consumes_resource
                    || parent.resource_cleanup == Cleanup::None
                    || parent.abi != AbiType::Handle
                    || output.direction != Direction::Out
                    || output.abi != AbiType::Handle
                    || output.cleanup == Cleanup::None
                {
                    return Err("win32.contract-shape-conflict: parent retention requires a non-null borrowed resource and owned output".into());
                }
            }
            ResourceEffect::AddFileCompletionModes {
                handle_parameter,
                flags_parameter,
            } => {
                let handle = native_parameter(function, handle_parameter)?;
                let flags = native_parameter(function, flags_parameter)?;
                if !matches!(handle.typ, ValueType::Handle { .. })
                    || handle.abi != AbiType::Handle
                    || handle.direction != Direction::In
                    || handle.pointer_depth != 0
                    || handle.buffer.is_some()
                    || handle.cleanup != Cleanup::None
                    || handle.consumes_resource
                    || handle.resource_cleanup != Cleanup::CloseHandle
                    || flags.abi != AbiType::U8
                    || flags.direction != Direction::In
                    || flags.pointer_depth != 0
                    || flags.buffer.is_some()
                    || !matches!(
                        flags.typ,
                        ValueType::Scalar(Scalar::U8)
                            | ValueType::Enum {
                                underlying: EnumUnderlying::U8,
                                ..
                            }
                    )
                {
                    return Err("win32.contract-shape-conflict: file completion state requires a borrowed CloseHandle resource and native U8 input flags".into());
                }
            }
        }
    }
    Ok(())
}

fn native_parameter(
    function: &FunctionContract,
    index: usize,
) -> Result<&ParameterContract, String> {
    function
        .parameters
        .get(index)
        .ok_or_else(|| format!("win32.contract-shape-conflict: missing native parameter {index}"))
}

fn validate_result_target(function: &FunctionContract, target: ResultTarget) -> Result<(), String> {
    match target {
        ResultTarget::Return {} if function.return_type.is_none() => {
            Err("win32.contract-shape-conflict: void return has no native result".into())
        }
        ResultTarget::Return {} => Ok(()),
        ResultTarget::Parameter { index } => {
            let output = native_parameter(function, index)?;
            if output.direction == Direction::In
                || output.pointer_depth == 0
                || output.buffer.is_some()
                || !matches!(
                    output.typ,
                    ValueType::Scalar(_)
                        | ValueType::Enum { .. }
                        | ValueType::Handle { .. }
                        | ValueType::DataPointer
                        | ValueType::ComInterface { .. }
                        | ValueType::OwnedStringOut(_)
                )
            {
                return Err(
                    "win32.contract-shape-conflict: rule requires a native output slot".into(),
                );
            }
            Ok(())
        }
        ResultTarget::AggregateField { parameter, field } => {
            native_result_field(function, parameter, field).map(|_| ())
        }
    }
}

fn native_result_field(
    function: &FunctionContract,
    parameter: usize,
    field: usize,
) -> Result<&NativeField, String> {
    let parameter = native_parameter(function, parameter)?;
    let ValueType::NativeStructPointer { layout } = &parameter.typ else {
        return Err(
            "win32.contract-shape-conflict: field result requires a native struct pointer".into(),
        );
    };
    if parameter.direction == Direction::In
        || parameter.pointer_depth != 1
        || parameter.buffer.is_some()
    {
        return Err(
            "win32.contract-shape-conflict: field result requires an output aggregate pointee"
                .into(),
        );
    }
    layout
        .output_fields
        .get(field)
        .and_then(|name| layout.x64.fields.iter().find(|field| field.name == *name))
        .ok_or_else(|| {
            "win32.contract-shape-conflict: missing declared aggregate result field".into()
        })
}

fn validate_condition_metadata(
    function: &FunctionContract,
    condition: &Condition,
) -> Result<(), String> {
    if let Some(value) = condition.return_value {
        let mask = function
            .return_abi
            .and_then(|abi| abi.native_type().integer_mask(64))
            .ok_or(
                "win32.contract-shape-conflict: return condition requires native integer bits",
            )?;
        if value & !mask != 0 {
            return Err(
                "win32.contract-shape-conflict: return condition exceeds native width".into(),
            );
        }
    }
    for predicate in &condition.inputs {
        let input = native_parameter(function, predicate.parameter())?;
        let integer_input = input.buffer.is_none()
            && matches!(
                (input.direction, input.pointer_depth),
                (Direction::In, 0) | (Direction::InOut, 1)
            );
        match predicate {
            InputPredicate::BitsIn { mask, .. } => {
                if !integer_input
                    || !matches!(
                        input.typ,
                        ValueType::Scalar(_) | ValueType::Enum { .. } | ValueType::Handle { .. }
                    )
                    || !input
                        .abi
                        .native_type()
                        .integer_mask(64)
                        .is_some_and(|width| mask & !width == 0)
                {
                    return Err("win32.contract-shape-conflict: bits predicate requires a width-compatible native integer input".into());
                }
            }
            InputPredicate::HandleIn { .. } => {
                if !integer_input
                    || input.abi != AbiType::Handle
                    || !matches!(input.typ, ValueType::Handle { .. })
                {
                    return Err(
                        "win32.contract-shape-conflict: handle-in requires a native handle input"
                            .into(),
                    );
                }
            }
            InputPredicate::NullOrEmpty { element_width, .. } => {
                let encoding_matches = matches!(
                    (&input.typ, element_width),
                    (ValueType::StringPointer(StringEncoding::Ansi), 1)
                        | (ValueType::StringPointer(StringEncoding::Wide), 2)
                );
                if input.direction != Direction::In
                    || input.pointer_depth != 0
                    || input.buffer.is_some()
                    || input.abi != AbiType::Pointer
                    || !encoding_matches
                {
                    return Err("win32.contract-shape-conflict: null-or-empty requires a verified native string input and matching encoding width".into());
                }
            }
        }
    }
    Ok(())
}

fn validate_result_ownership(
    function: &FunctionContract,
    target: ResultTarget,
    ownership: ResultOwnership,
) -> Result<(), String> {
    if let ResultTarget::AggregateField { parameter, field } = target {
        let field = native_result_field(function, parameter, field)?;
        return match (&field.typ, ownership) {
            (NativeFieldType::Scalar(_), ResultOwnership::Value {}) => Ok(()),
            (
                NativeFieldType::Handle { cleanup } | NativeFieldType::Pointer { cleanup },
                ResultOwnership::Owned { cleanup: expected },
            ) if *cleanup != Cleanup::None && *cleanup == expected => Ok(()),
            _ => Err("win32.contract-shape-conflict: aggregate field ownership lacks matching native type and cleanup provenance".into()),
        };
    }
    let (typ, native_name, cleanup) = match target {
        ResultTarget::Return {} => (
            function.return_type.as_ref().ok_or("void result")?,
            &function.return_native_name,
            function.return_cleanup,
        ),
        ResultTarget::Parameter { index } => {
            let output = native_parameter(function, index)?;
            (&output.typ, &output.native_name, output.cleanup)
        }
        ResultTarget::AggregateField { .. } => unreachable!("aggregate field checked above"),
    };
    match ownership {
        ResultOwnership::OwnedCom { iid } => {
            if !matches!(typ, ValueType::ComInterface { iid: native, .. }
                if native.replace('-', "") == format!("{:032x}", u128::from_be_bytes(iid)))
            {
                return Err("win32.contract-shape-conflict: COM output IID mismatch".into());
            }
        }
        ResultOwnership::Owned { cleanup: expected } => {
            if cleanup != expected {
                return Err("win32.contract-shape-conflict: result ownership lacks matching native cleanup provenance".into());
            }
        }
        ResultOwnership::AliasInput { parameter } => {
            let input = native_parameter(function, parameter)?;
            let target_is_handle = match target {
                ResultTarget::Return {} => {
                    function.return_pointer_depth == 0
                        && function.return_abi == Some(AbiType::Handle)
                }
                ResultTarget::Parameter { index } => {
                    let output = native_parameter(function, index)?;
                    output.direction == Direction::Out
                        && output.pointer_depth == 1
                        && output.abi == AbiType::Handle
                }
                ResultTarget::AggregateField { .. } => {
                    unreachable!("aggregate field checked above")
                }
            };
            if !target_is_handle
                || !matches!(typ, ValueType::Handle { .. })
                || !matches!(input.typ, ValueType::Handle { .. })
                || input.native_name != *native_name
                || input.abi != AbiType::Handle
                || input.direction != Direction::In
                || input.pointer_depth != 0
                || input.buffer.is_some()
                || input.cleanup != Cleanup::None
                || input.consumes_resource
                || (cleanup != Cleanup::None && input.resource_cleanup != cleanup)
            {
                return Err("win32.contract-shape-conflict: alias requires matching native handle identity and borrowed input resource".into());
            }
        }
        ResultOwnership::Value {} | ResultOwnership::Borrowed {} => {}
    }
    Ok(())
}

fn map_return(
    function: &RawFunction,
    policy: &FunctionPolicy<'_>,
) -> Result<(Option<ValueType>, Option<AbiType>, Cleanup), Rejection> {
    let raw = &function.return_type;
    if matches!(raw.base, RawBaseType::Void) && raw.pointer_depth == 0 {
        return Ok((None, None, Cleanup::None));
    }
    if raw.pointer_depth > 0
        && let Some(cleanup) = function.return_free_with.as_deref()
    {
        return Ok((
            Some(ValueType::DataPointer),
            Some(AbiType::Pointer),
            parse_cleanup(cleanup)?,
        ));
    }
    if let RawBaseType::Named {
        namespace,
        name,
        kind: RawNamedKind::Handle { .. },
    } = &raw.base
        && raw.pointer_depth == 0
    {
        let cleanup = if let Some(cleanup) = function.return_free_with.as_deref() {
            parse_cleanup(cleanup)?
        } else if policy.borrowed_return() {
            Cleanup::None
        } else if let Some(owned) = policy.owned_return() {
            if !compatible_handle_cleanup(raw, owned) {
                return Err("owned return evidence conflicts with native handle cleanup".into());
            }
            owned
        } else if !handle_requires_return_ownership(raw) {
            Cleanup::None
        } else {
            return Err(Code::MissingHandleReturnOwnership.reject(format!(
                "direct handle return `{name}` has no verified ownership and success-sentinel contract"
            )));
        };
        return Ok((
            Some(ValueType::Handle {
                namespace: namespace.clone(),
                name: name.clone(),
            }),
            Some(AbiType::Handle),
            cleanup,
        ));
    }
    if let RawBaseType::Named {
        kind: RawNamedKind::FunctionPointer,
        ..
    } = &raw.base
        && raw.pointer_depth == 0
    {
        return Ok((
            Some(ValueType::FunctionPointer),
            Some(AbiType::FunctionPointer),
            Cleanup::None,
        ));
    }
    let (typ, abi, cleanup) =
        map_type(raw, RawDirection::In, function.return_free_with.as_deref())?;
    if matches!(
        typ,
        ValueType::DataPointer
            | ValueType::StringPointer(_)
            | ValueType::NativeStructPointer { .. }
            | ValueType::NativeUnionPointer { .. }
            | ValueType::ScalarPointer { .. }
            | ValueType::GuidPointer
            | ValueType::NullPointer
            | ValueType::ComInterface { .. }
            | ValueType::StringPointerPointer(_)
            | ValueType::OwnedStringOut(_)
    ) && cleanup == Cleanup::None
    {
        return Err(
            Code::PointerReturn.reject("pointer return lifetime and ownership are not modeled")
        );
    }
    Ok((Some(typ), Some(abi), cleanup))
}

fn map_parameter_type(
    raw: &RawType,
    direction: RawDirection,
    free_with: Option<&str>,
) -> Result<(ValueType, AbiType, Cleanup), Rejection> {
    let (typ, abi, mut cleanup) = map_type(raw, direction, free_with)?;
    if direction == RawDirection::In {
        cleanup = Cleanup::None;
    }
    Ok((typ, abi, cleanup))
}

fn map_type(
    raw: &RawType,
    direction: RawDirection,
    free_with: Option<&str>,
) -> Result<(ValueType, AbiType, Cleanup), Rejection> {
    match (&raw.base, raw.pointer_depth) {
        (RawBaseType::Scalar(scalar), 0) => {
            let scalar = map_scalar(*scalar);
            Ok((ValueType::Scalar(scalar), scalar_abi(scalar), Cleanup::None))
        }
        (RawBaseType::Scalar(scalar), 1)
            if matches!(direction, RawDirection::Out | RawDirection::InOut) =>
        {
            let scalar = map_scalar(*scalar);
            Ok((ValueType::Scalar(scalar), scalar_abi(scalar), Cleanup::None))
        }
        (RawBaseType::Scalar(scalar), 1) if direction == RawDirection::In => {
            let scalar = map_scalar(*scalar);
            Ok((
                ValueType::ScalarPointer { scalar },
                AbiType::Pointer,
                Cleanup::None,
            ))
        }
        (
            RawBaseType::Named {
                namespace,
                name,
                kind:
                    RawNamedKind::Enum {
                        underlying,
                        members,
                        is_flags,
                    },
            },
            pointer_depth,
        ) if pointer_depth == 0
            || (pointer_depth == 1
                && matches!(direction, RawDirection::Out | RawDirection::InOut)) =>
        {
            let underlying =
                map_enum_underlying(*underlying).map_err(|e| Code::EnumAbi.reject(e))?;
            let _ = (members, is_flags);
            Ok((
                ValueType::Enum {
                    namespace: namespace.clone(),
                    name: name.clone(),
                    underlying,
                },
                enum_abi(underlying),
                Cleanup::None,
            ))
        }
        (
            RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::Handle { cleanup: _ },
            },
            pointer_depth,
        ) if pointer_depth == 0
            || (pointer_depth == 1
                && matches!(direction, RawDirection::Out | RawDirection::InOut)) =>
        {
            let cleanup = if pointer_depth == 0 || direction == RawDirection::In {
                Cleanup::None
            } else {
                free_with
                    .map(parse_cleanup)
                    .transpose()?
                    .unwrap_or(Cleanup::None)
            };
            Ok((
                ValueType::Handle {
                    namespace: namespace.clone(),
                    name: name.clone(),
                },
                AbiType::Handle,
                cleanup,
            ))
        }

        (
            RawBaseType::Named {
                kind: RawNamedKind::DataPointer,
                ..
            },
            0,
        ) => Ok((
            ValueType::DataPointer,
            AbiType::Pointer,
            free_with
                .map(parse_cleanup)
                .transpose()?
                .unwrap_or(Cleanup::None),
        )),
        (
            RawBaseType::Named {
                kind: RawNamedKind::StringPointer { encoding },
                ..
            },
            0,
        ) => Ok((
            ValueType::StringPointer(match encoding {
                RawStringEncoding::Utf16 => StringEncoding::Wide,
                RawStringEncoding::Ansi => StringEncoding::Ansi,
            }),
            AbiType::Pointer,
            free_with
                .map(parse_cleanup)
                .transpose()?
                .unwrap_or(Cleanup::None),
        )),
        (
            RawBaseType::Named {
                kind: RawNamedKind::FunctionPointer,
                ..
            },
            0,
        ) if direction == RawDirection::In => {
            Err(Code::Callback.reject("managed callback thunks are not implemented"))
        }
        (
            RawBaseType::Named {
                kind: RawNamedKind::FunctionPointer,
                ..
            },
            0,
        ) => Ok((
            ValueType::FunctionPointer,
            AbiType::FunctionPointer,
            Cleanup::None,
        )),
        (
            RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            },
            1,
        ) => {
            let layout = validate_native_layout(namespace, name, layout)?;
            let typ = match layout.kind {
                NativeAggregateKind::Struct => ValueType::NativeStructPointer { layout },
                NativeAggregateKind::Union => ValueType::NativeUnionPointer { layout },
            };
            Ok((typ, AbiType::Pointer, Cleanup::None))
        }
        (
            RawBaseType::Named {
                kind: RawNamedKind::NativeStruct { .. },
                ..
            },
            0,
        ) => {
            let RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            } = &raw.base
            else {
                unreachable!()
            };
            let layout = validate_native_layout(namespace, name, layout)?;
            if !native_layout_supports_by_value(&layout) {
                if layout.kind != NativeAggregateKind::Struct
                    || native_layout_contains_union(&layout)
                {
                    return Err(Code::ByValueAggregate
                        .reject("by-value native aggregate contains unsupported union fields"));
                }
                if matches!(layout.x64.size, 3 | 5 | 6 | 7) {
                    return Err(Code::ByValueAggregate.reject(format!(
                        "Win64 by-value native aggregate size {} is unsupported",
                        layout.x64.size
                    )));
                }
                return Err(Code::ByValueAggregate
                    .reject("by-value native aggregate layout is unsupported"));
            }
            Ok((
                ValueType::NativeStruct { layout },
                AbiType::Pointer,
                Cleanup::None,
            ))
        }
        (
            RawBaseType::Named {
                kind: RawNamedKind::Guid,
                ..
            },
            1,
        ) => Ok((ValueType::GuidPointer, AbiType::Pointer, Cleanup::None)),
        (
            RawBaseType::Named {
                name,
                kind: RawNamedKind::ComInterface { iid },
                ..
            },
            0,
        ) if direction == RawDirection::In => Ok((
            ValueType::ComInterface {
                name: name.clone(),
                iid: iid.clone(),
            },
            AbiType::Pointer,
            Cleanup::None,
        )),
        (
            RawBaseType::Named {
                kind: RawNamedKind::StringPointer { encoding },
                ..
            },
            1,
        ) if direction == RawDirection::In => Ok((
            ValueType::StringPointerPointer(match encoding {
                RawStringEncoding::Utf16 => StringEncoding::Wide,
                RawStringEncoding::Ansi => StringEncoding::Ansi,
            }),
            AbiType::Pointer,
            Cleanup::None,
        )),
        (
            RawBaseType::Named {
                namespace,
                name,
                kind,
            },
            _,
        ) => {
            let (label, code) = match kind {
                RawNamedKind::Enum { .. } => ("enum", Code::EnumPointerDepth),
                RawNamedKind::Handle { .. } => ("handle", Code::HandlePointerDepth),
                RawNamedKind::OpaquePointerHandle => {
                    ("opaque pointer handle", Code::HandlePointerDepth)
                }
                RawNamedKind::StringPointer { .. } => ("string pointer", Code::StringPointerDepth),
                RawNamedKind::DataPointer => ("data pointer", Code::DataPointerDepth),
                RawNamedKind::FunctionPointer => ("function pointer", Code::FunctionPointerDepth),
                RawNamedKind::Guid => ("GUID", Code::GuidShape),
                RawNamedKind::ComInterface { .. } => ("COM interface", Code::ComInterfaceParam),
                RawNamedKind::NativeStruct { .. } => {
                    ("native aggregate", Code::AggregatePointerDepth)
                }
                RawNamedKind::Unknown => ("unknown native type", Code::UnknownNativeType),
            };
            Err(code.reject(format!(
                "unsupported {label} {namespace}.{name} pointer depth {}",
                raw.pointer_depth
            )))
        }
        (RawBaseType::Unknown(reason), _) => {
            Err(Code::UnknownNativeType.reject(format!("native type is unknown: {reason}")))
        }
        (RawBaseType::Void, _) => {
            Err(Code::VoidPointer.reject("void is not a parameter or pointer value"))
        }
        (RawBaseType::Scalar(_), _) => Err(Code::ScalarPointerDepth.reject(format!(
            "unsupported scalar pointer depth {}",
            raw.pointer_depth
        ))),
    }
}

fn native_fields_by_value_compatible(fields: &[NativeField]) -> bool {
    fields.iter().all(|field| match &field.typ {
        NativeFieldType::Union { .. } => false,
        NativeFieldType::Struct {
            layout,
            by_value_compatible,
            ..
        } => *by_value_compatible && native_fields_by_value_compatible(&layout.fields),
        NativeFieldType::Scalar(_) | NativeFieldType::Guid => true,
        NativeFieldType::Pointer { .. } | NativeFieldType::Handle { .. } => false,
    })
}

fn native_layout_contains_union(layout: &NativeLayout) -> bool {
    fn fields_contain_union(fields: &[NativeField]) -> bool {
        fields.iter().any(|field| match &field.typ {
            NativeFieldType::Union { .. } => true,
            NativeFieldType::Struct { layout, .. } => fields_contain_union(&layout.fields),
            NativeFieldType::Scalar(_)
            | NativeFieldType::Guid
            | NativeFieldType::Pointer { .. }
            | NativeFieldType::Handle { .. } => false,
        })
    }
    fields_contain_union(&layout.x86.fields)
        || fields_contain_union(&layout.x64.fields)
        || fields_contain_union(&layout.arm64.fields)
}

fn native_layout_supports_by_value(layout: &NativeLayout) -> bool {
    layout.kind == NativeAggregateKind::Struct
        && layout.by_value_compatible
        && !matches!(layout.x64.size, 3 | 5 | 6 | 7)
        && native_fields_by_value_compatible(&layout.x86.fields)
        && native_fields_by_value_compatible(&layout.x64.fields)
        && native_fields_by_value_compatible(&layout.arm64.fields)
}

#[derive(Debug, Clone, Copy)]
enum LayoutArchitecture {
    X86,
    X64,
    Arm64,
}

impl LayoutArchitecture {
    const fn pointer_size(self) -> usize {
        match self {
            Self::X86 => 4,
            Self::X64 | Self::Arm64 => 8,
        }
    }

    const fn supports(self, architectures: RawArchitectures) -> bool {
        match self {
            Self::X86 => architectures.x86,
            Self::X64 => architectures.x64,
            Self::Arm64 => architectures.arm64,
        }
    }
}

fn validate_native_layout(
    namespace: &str,
    name: &str,
    raw: &RawNativeLayoutSet,
) -> Result<NativeLayout, Rejection> {
    if Registry::builtin()?
        .type_entry(namespace, name)
        .is_some_and(|entry| entry.aggregate.is_some())
        && raw.evidence.is_none()
    {
        return Err(format!("win32.missing-type-evidence: {namespace}.{name}").into());
    }
    if raw.recursive {
        return Err(Code::ByValueAggregate.reject(format!(
            "recursive by-value native layout {namespace}.{name}"
        )));
    }
    let mut visiting = BTreeSet::new();
    let (x86, x86_by_value) = compute_native_layout(raw, LayoutArchitecture::X86, &mut visiting)?;
    let (x64, x64_by_value) = compute_native_layout(raw, LayoutArchitecture::X64, &mut visiting)?;
    let (arm64, arm64_by_value) =
        compute_native_layout(raw, LayoutArchitecture::Arm64, &mut visiting)?;
    let kind = raw
        .variants
        .first()
        .map(|variant| match variant.kind {
            RawLayoutKind::Sequential => NativeAggregateKind::Struct,
            RawLayoutKind::Union => NativeAggregateKind::Union,
            RawLayoutKind::Unknown => NativeAggregateKind::Struct,
        })
        .ok_or_else(|| format!("{namespace}.{name} has no native layout variants"))?;
    if raw.variants.iter().any(|variant| {
        matches!(
            (kind, variant.kind),
            (NativeAggregateKind::Struct, RawLayoutKind::Union)
                | (NativeAggregateKind::Union, RawLayoutKind::Sequential)
        )
    }) {
        return Err(Code::ArchitecturePolicy.reject(format!(
            "architecture variants disagree on aggregate kind for {namespace}.{name}"
        )));
    }
    let contract = Registry::builtin()?.layout_contract(raw)?;
    let output_fields = x64
        .fields
        .iter()
        .filter(|field| {
            contract.is_some_and(|contract| {
                contract
                    .fields
                    .iter()
                    .any(|policy| policy.name == field.name && policy.contract.is_output())
            })
        })
        .map(|field| field.name.clone())
        .collect();
    let layout = NativeLayout {
        namespace: namespace.into(),
        name: name.into(),
        kind,
        by_value_compatible: kind == NativeAggregateKind::Struct
            && x86_by_value
            && x64_by_value
            && arm64_by_value
            && !matches!(x64.size, 3 | 5 | 6 | 7),
        require_explicit_output_contract: contract
            .is_some_and(|contract| contract.require_explicit_output_contract),
        output_fields,
        x86,
        x64,
        arm64,
    };
    validate_native_result_layout(&layout)?;
    Ok(layout)
}

fn validate_native_result_layout(layout: &NativeLayout) -> Result<(), String> {
    fn contains_owned_field(typ: &NativeFieldType) -> bool {
        match typ {
            NativeFieldType::Handle { cleanup } | NativeFieldType::Pointer { cleanup } => {
                *cleanup != Cleanup::None
            }
            NativeFieldType::Struct { layout, .. } | NativeFieldType::Union { layout, .. } => {
                layout
                    .fields
                    .iter()
                    .any(|field| contains_owned_field(&field.typ))
            }
            NativeFieldType::Scalar(_) | NativeFieldType::Guid => false,
        }
    }
    let output_names = layout.output_fields.iter().collect::<BTreeSet<_>>();
    if output_names.len() != layout.output_fields.len()
        || output_names.len() > dynwinrt_win32_contracts::MAX_PARAMETERS
    {
        return Err("native aggregate result fields must have unique bounded names".into());
    }
    if !output_names.is_empty() && layout.kind != NativeAggregateKind::Struct {
        return Err("native union result fields require a dedicated active-field contract".into());
    }
    let mut expected_types = None;
    for (native, architecture) in [
        (&layout.x86, LayoutArchitecture::X86),
        (&layout.x64, LayoutArchitecture::X64),
        (&layout.arm64, LayoutArchitecture::Arm64),
    ] {
        let mut names = Vec::new();
        let mut types = Vec::new();
        let mut end = 0;
        let mut field_names = BTreeSet::new();
        for field in &native.fields {
            if let NativeFieldType::Struct { .. } | NativeFieldType::Union { .. } = &field.typ {
                if contains_owned_field(&field.typ) {
                    return Err(
                        "nested owned native fields require a dedicated result contract".into(),
                    );
                }
            } else if contains_owned_field(&field.typ) && !output_names.contains(&field.name) {
                return Err(
                    "owned native handle field is missing from aggregate result fields".into(),
                );
            }
            if output_names.is_empty() {
                continue;
            }
            if !field_names.insert(&field.name) {
                return Err("native aggregate result layout has duplicate field names".into());
            }
            let element_size = match &field.typ {
                NativeFieldType::Scalar(scalar) => {
                    native_scalar_size_alignment(*scalar, architecture).0
                }
                NativeFieldType::Guid => 16,
                NativeFieldType::Pointer { .. } | NativeFieldType::Handle { .. } => {
                    architecture.pointer_size()
                }
                NativeFieldType::Struct { layout, .. } | NativeFieldType::Union { layout, .. } => {
                    layout.size
                }
            };
            let size = element_size
                .checked_mul(field.count as usize)
                .ok_or("native aggregate result field size overflow")?;
            end = field
                .offset
                .checked_add(size)
                .filter(|_| field.count > 0 && field.offset >= end)
                .ok_or("native aggregate result field layout overlaps or overflows")?;
            if end > native.size
                || !native.alignment.is_power_of_two()
                || native.size % native.alignment != 0
            {
                return Err("native aggregate result field is outside its native layout".into());
            }
            if !output_names.contains(&field.name) {
                continue;
            }
            if field.count != 1
                || !(matches!(field.typ, NativeFieldType::Scalar(_))
                    || matches!(
                        field.typ,
                        NativeFieldType::Handle { cleanup } | NativeFieldType::Pointer { cleanup }
                            if cleanup != Cleanup::None
                    ))
            {
                return Err(
                    "aggregate result field requires a scalar or independently owned handle/pointer"
                        .into(),
                );
            }
            names.push(field.name.clone());
            types.push(field.typ.clone());
        }
        if names != layout.output_fields {
            return Err("aggregate result fields must follow native declaration order on every architecture".into());
        }
        if expected_types
            .as_ref()
            .is_some_and(|expected| *expected != types)
        {
            return Err("aggregate result field types differ between native architectures".into());
        }
        expected_types = Some(types);
    }
    Ok(())
}

fn compute_native_layout(
    raw: &RawNativeLayoutSet,
    architecture: LayoutArchitecture,
    visiting: &mut BTreeSet<String>,
) -> Result<(NativeArchitectureLayout, bool), Rejection> {
    let candidates = raw
        .variants
        .iter()
        .filter(|variant| architecture.supports(variant.architectures))
        .collect::<Vec<_>>();
    let [variant] = candidates.as_slice() else {
        return Err(Code::ArchitecturePolicy.reject(if candidates.is_empty() {
            format!("missing {architecture:?} native layout facts")
        } else {
            format!("ambiguous {architecture:?} native layout facts")
        }));
    };
    let contract = Registry::builtin()?.layout_contract(raw)?;
    if let Some(contract) = contract {
        if contract
            .fields
            .iter()
            .any(|policy| !variant.fields.iter().any(|field| field.name == policy.name))
        {
            return Err("aggregate evidence refers to a missing native field".into());
        }
        if let Some(size_field) = &contract.size_field
            && !variant.fields.iter().any(|field| {
                field.name == *size_field
                    && field.typ.pointer_depth == 0
                    && field.typ.base == RawBaseType::Scalar(RawScalar::U32)
            })
        {
            return Err("aggregate size field is not a native u32".into());
        }
        for policy in &contract.fields {
            if let FieldContract::RetainedCountedBuffer { length_field, .. }
            | FieldContract::OwnedBytesPointer { length_field, .. } = &policy.contract
            {
                if !variant.fields.iter().any(|field| {
                    field.name == *length_field
                        && field.typ.pointer_depth == 0
                        && field.typ.base == RawBaseType::Scalar(RawScalar::U32)
                }) {
                    return Err("counted buffer length field is not a native u32".into());
                }
            }
        }
    }
    compute_native_layout_variant(variant, architecture, visiting, contract)
}

fn compute_native_layout_variant(
    raw: &RawNativeLayout,
    architecture: LayoutArchitecture,
    visiting: &mut BTreeSet<String>,
    contract: Option<&AggregateContract>,
) -> Result<(NativeArchitectureLayout, bool), Rejection> {
    if raw.kind == RawLayoutKind::Unknown || raw.fields.is_empty() {
        return Err("native aggregate has unknown or empty layout".into());
    }
    let packing = match raw.packing {
        RawPacking::Default => 8usize,
        RawPacking::Explicit(value) if value.is_power_of_two() => usize::from(value),
        RawPacking::Explicit(value) => {
            return Err(format!("invalid native packing {value}").into());
        }
    };
    let mut fields = Vec::with_capacity(raw.fields.len());
    let mut cursor = 0usize;
    let mut aggregate_alignment = 1usize;
    for raw_field in &raw.fields {
        if raw_field.bitfield {
            return Err(Code::Bitfield.reject(format!(
                "native bitfield `{}` requires dedicated accessors",
                raw_field.name
            )));
        }
        if raw_field.flexible_array {
            return Err(Code::FlexibleArray.reject(format!(
                "flexible native array `{}` requires a variable-size contract",
                raw_field.name
            )));
        }
        if let Some(forced_alignment) = raw.forced_alignment {
            if !forced_alignment.is_power_of_two() || forced_alignment > 8 {
                return Err(Code::ContractValidation.reject(format!(
                    "unsupported forced native alignment {forced_alignment}"
                )));
            }
            aggregate_alignment = aggregate_alignment.max(forced_alignment);
        }
        let field_contract = contract
            .and_then(|c| c.fields.iter().find(|p| p.name == raw_field.name))
            .map(|p| &p.contract);
        let (typ, element_size, element_alignment) =
            native_field_type(&raw_field.typ, architecture, visiting, field_contract)?;
        let count = raw_field.fixed_count.unwrap_or(1);
        match field_contract {
            Some(FieldContract::InlineUtf16 { capacity })
                if *capacity < 2 || count != *capacity as usize =>
            {
                return Err("inline UTF-16 capacity conflicts with native array".into());
            }
            Some(FieldContract::GuidInput {} | FieldContract::U32UnionInput { .. })
                if count != 1 =>
            {
                return Err("scalar builder input cannot target an array".into());
            }
            _ => {}
        }
        if field_contract.is_some_and(FieldContract::is_output)
            && (raw.kind != RawLayoutKind::Sequential || count != 1)
        {
            return Err(
                "native aggregate result arrays and unions require dedicated field contracts"
                    .into(),
            );
        }
        let count_u32 = u32::try_from(count)
            .map_err(|_| format!("fixed array `{}` exceeds u32", raw_field.name))?;
        if count_u32 == 0 {
            return Err(Code::AggregateField
                .reject(format!("fixed array `{}` has zero length", raw_field.name)));
        }
        let field_size = element_size
            .checked_mul(count)
            .ok_or_else(|| format!("field `{}` size overflows", raw_field.name))?;
        let effective_alignment = element_alignment.min(packing);
        aggregate_alignment = aggregate_alignment.max(effective_alignment);
        let offset = if raw.kind == RawLayoutKind::Union {
            0
        } else {
            align_up(cursor, effective_alignment)?
        };
        cursor = cursor.max(
            offset
                .checked_add(field_size)
                .ok_or_else(|| format!("field `{}` end overflows", raw_field.name))?,
        );
        fields.push(NativeField {
            name: raw_field.name.clone(),
            offset,
            count: count_u32,
            typ,
        });
    }
    let natural_size = align_up(cursor, aggregate_alignment)?;
    let size = match raw.declared_size {
        Some(size) if size < cursor || size % aggregate_alignment != 0 => {
            return Err(Code::ContractValidation.reject(format!(
                "declared aggregate size {size} cannot contain {cursor} bytes at alignment {aggregate_alignment}"
            )));
        }
        Some(size) => size,
        None => natural_size,
    };
    let by_value_compatible = raw.kind == RawLayoutKind::Sequential
        && raw.packing == RawPacking::Default
        && raw.forced_alignment.is_none()
        && native_fields_by_value_compatible(&fields);
    Ok((
        NativeArchitectureLayout {
            size,
            alignment: aggregate_alignment,
            fields,
        },
        by_value_compatible,
    ))
}

fn native_field_type(
    raw: &RawType,
    architecture: LayoutArchitecture,
    visiting: &mut BTreeSet<String>,
    contract: Option<&FieldContract>,
) -> Result<(NativeFieldType, usize, usize), Rejection> {
    if let Some(contract) = contract {
        let width = architecture.pointer_size();
        match contract {
            FieldContract::RetainedPointer { .. } | FieldContract::NullPointer {} => {
                if raw.pointer_depth == 0
                    && !matches!(
                        &raw.base,
                        RawBaseType::Named {
                            kind: RawNamedKind::DataPointer | RawNamedKind::StringPointer { .. },
                            ..
                        }
                    )
                {
                    return Err("retained field evidence requires a data pointer".into());
                }
                return Ok((
                    NativeFieldType::Pointer {
                        cleanup: Cleanup::None,
                    },
                    width,
                    width,
                ));
            }
            FieldContract::RetainedString { encoding, .. } => {
                let expected = match encoding {
                    crate::win32_contracts::Encoding::Utf16 => {
                        crate::win32_metadata::RawStringEncoding::Utf16
                    }
                    crate::win32_contracts::Encoding::Ansi => {
                        crate::win32_metadata::RawStringEncoding::Ansi
                    }
                };
                if raw.pointer_depth != 0
                    || !matches!(
                        &raw.base,
                        RawBaseType::Named {
                            kind: RawNamedKind::StringPointer { encoding: actual },
                            ..
                        } if *actual == expected
                    )
                {
                    return Err("retained string field evidence conflicts with native ABI".into());
                }
                return Ok((
                    NativeFieldType::Pointer {
                        cleanup: Cleanup::None,
                    },
                    width,
                    width,
                ));
            }
            FieldContract::RetainedCountedBuffer { .. } => {
                let is_byte_ptr = (raw.pointer_depth == 1
                    && matches!(
                        raw.base,
                        RawBaseType::Scalar(RawScalar::U8) | RawBaseType::Void
                    ))
                    || (raw.pointer_depth == 0
                        && matches!(
                            &raw.base,
                            RawBaseType::Named {
                                kind: RawNamedKind::DataPointer
                                    | RawNamedKind::StringPointer {
                                        encoding: crate::win32_metadata::RawStringEncoding::Ansi
                                    },
                                ..
                            }
                        ));
                if !is_byte_ptr {
                    return Err("counted buffer field evidence requires a byte pointer".into());
                }
                return Ok((
                    NativeFieldType::Pointer {
                        cleanup: Cleanup::None,
                    },
                    width,
                    width,
                ));
            }
            FieldContract::OwnedBytesPointer { cleanup, .. } => {
                let is_byte_ptr = (raw.pointer_depth == 1
                    && matches!(
                        raw.base,
                        RawBaseType::Scalar(RawScalar::U8) | RawBaseType::Void
                    ))
                    || (raw.pointer_depth == 0
                        && matches!(
                            &raw.base,
                            RawBaseType::Named {
                                kind: RawNamedKind::DataPointer,
                                ..
                            }
                        ));
                if !is_byte_ptr || !cleanup.owns_resource() {
                    return Err(
                        "owned bytes pointer field evidence requires a byte pointer and concrete cleanup"
                            .into(),
                    );
                }
                return Ok((NativeFieldType::Pointer { cleanup: *cleanup }, width, width));
            }
            FieldContract::InlineUtf16 { .. }
                if raw.pointer_depth == 0 && raw.base == RawBaseType::Scalar(RawScalar::Char16) => {
            }
            FieldContract::GuidInput {}
                if raw.pointer_depth == 0
                    && matches!(
                        raw.base,
                        RawBaseType::Named {
                            kind: RawNamedKind::Guid,
                            ..
                        }
                    ) => {}
            FieldContract::U32UnionInput { member } => {
                let (NativeFieldType::Union { layout, .. }, 4, alignment) =
                    native_field_type(raw, architecture, visiting, None)?
                else {
                    return Err("u32 union input requires a four-byte native union".into());
                };
                if !layout.fields.iter().any(|arm| &arm.name == member)
                    || layout.fields.iter().any(|arm| {
                        arm.count != 1 || arm.typ != NativeFieldType::Scalar(NativeScalar::U32)
                    })
                {
                    return Err(
                        "u32 union input requires a selected member and only ULONG arms".into(),
                    );
                }
                return Ok((NativeFieldType::Scalar(NativeScalar::U32), 4, alignment));
            }
            FieldContract::ZeroedPointerUnion {} => {
                let RawBaseType::Named {
                    kind: RawNamedKind::NativeStruct { layout },
                    ..
                } = &raw.base
                else {
                    return Err(
                        "zeroed pointer union evidence requires a nested union aggregate".into(),
                    );
                };
                if raw.pointer_depth != 0 {
                    return Err(
                        "zeroed pointer union evidence requires a by-value nested union".into(),
                    );
                }
                let candidates: Vec<_> = layout
                    .variants
                    .iter()
                    .filter(|variant| architecture.supports(variant.architectures))
                    .collect();
                let [variant] = candidates.as_slice() else {
                    return Err(
                        "zeroed pointer union is missing unambiguous architecture layout".into(),
                    );
                };
                if variant.kind != RawLayoutKind::Union || variant.fields.is_empty() {
                    return Err("zeroed pointer union evidence requires a nonempty union".into());
                }
                for arm in &variant.fields {
                    let is_ptr_sized_arm = arm.fixed_count.unwrap_or(1) == 1
                        && !arm.bitfield
                        && !arm.flexible_array
                        && (arm.typ.pointer_depth > 0
                            || matches!(
                                &arm.typ.base,
                                RawBaseType::Named {
                                    kind: RawNamedKind::Handle { .. }
                                        | RawNamedKind::DataPointer
                                        | RawNamedKind::StringPointer { .. },
                                    ..
                                }
                            ));
                    if !is_ptr_sized_arm {
                        return Err(
                            "zeroed pointer union arms must all be single pointer-width handles or pointers"
                                .into(),
                        );
                    }
                }
                return Ok((
                    NativeFieldType::Pointer {
                        cleanup: Cleanup::None,
                    },
                    width,
                    width,
                ));
            }
            FieldContract::BorrowedHandle { .. }
            | FieldContract::NullHandle {}
            | FieldContract::OwnedHandle { .. } => {
                if raw.pointer_depth != 0
                    || !matches!(
                        &raw.base,
                        RawBaseType::Named {
                            kind: RawNamedKind::Handle { .. },
                            ..
                        }
                    )
                {
                    return Err("handle field evidence requires a native handle value".into());
                }
                let cleanup = match contract {
                    FieldContract::OwnedHandle { cleanup } => *cleanup,
                    _ => Cleanup::None,
                };
                if cleanup != Cleanup::None && !compatible_handle_cleanup(raw, cleanup) {
                    return Err("owned field evidence conflicts with native cleanup".into());
                }
                return Ok((NativeFieldType::Handle { cleanup }, width, width));
            }
            FieldContract::BooleanInput { .. }
                if raw.pointer_depth == 0
                    && matches!(
                        raw.base,
                        RawBaseType::Scalar(RawScalar::Bool32 | RawScalar::I32)
                    ) => {}
            FieldContract::U16Input { .. }
                if raw.pointer_depth == 0
                    && matches!(
                        raw.base,
                        RawBaseType::Scalar(RawScalar::U16)
                            | RawBaseType::Named {
                                kind: RawNamedKind::Enum {
                                    underlying: RawScalar::U16,
                                    ..
                                },
                                ..
                            }
                    ) => {}
            FieldContract::U32Input { .. }
                if raw.pointer_depth == 0
                    && matches!(
                        raw.base,
                        RawBaseType::Scalar(RawScalar::U32)
                            | RawBaseType::Named {
                                kind: RawNamedKind::Enum {
                                    underlying: RawScalar::U32,
                                    ..
                                },
                                ..
                            }
                    ) => {}
            FieldContract::I32Input { .. }
                if raw.pointer_depth == 0
                    && matches!(
                        raw.base,
                        RawBaseType::Scalar(RawScalar::I32)
                            | RawBaseType::Named {
                                kind: RawNamedKind::Enum {
                                    underlying: RawScalar::I32,
                                    ..
                                },
                                ..
                            }
                    ) => {}
            FieldContract::OutputU32 {}
                if raw.pointer_depth == 0 && raw.base == RawBaseType::Scalar(RawScalar::U32) => {}
            FieldContract::InlineUtf16 { .. }
            | FieldContract::GuidInput {}
            | FieldContract::BooleanInput { .. }
            | FieldContract::U16Input { .. }
            | FieldContract::U32Input { .. }
            | FieldContract::I32Input { .. }
            | FieldContract::OutputU32 {} => {
                return Err("scalar field evidence conflicts with native ABI".into());
            }
        }
    }
    if raw.pointer_depth > 0
        || matches!(
            raw.base,
            RawBaseType::Named {
                kind: RawNamedKind::Handle { .. }
                    | RawNamedKind::DataPointer
                    | RawNamedKind::StringPointer { .. }
                    | RawNamedKind::FunctionPointer
                    | RawNamedKind::ComInterface { .. },
                ..
            }
        )
    {
        return Err(Code::PointerAggregate
            .reject("pointer-bearing native aggregate requires retained pointee ownership"));
    }
    match &raw.base {
        RawBaseType::Scalar(scalar) => {
            let scalar = native_scalar(*scalar)?;
            let (size, alignment) = native_scalar_size_alignment(scalar, architecture);
            Ok((NativeFieldType::Scalar(scalar), size, alignment))
        }
        RawBaseType::Named {
            kind: RawNamedKind::Guid,
            ..
        } => Ok((NativeFieldType::Guid, 16, 4)),
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::Enum { underlying, .. },
        } => {
            let _ = (namespace, name);
            let scalar = native_scalar(*underlying)?;
            let (size, alignment) = native_scalar_size_alignment(scalar, architecture);
            Ok((NativeFieldType::Scalar(scalar), size, alignment))
        }
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::NativeStruct { layout },
        } => {
            let identity = format!("{namespace}.{name}");
            if layout.recursive {
                return Err(Code::AggregateField
                    .reject(format!("recursive nested native layout {identity}")));
            }
            if Registry::builtin()?
                .layout_contract(layout)?
                .is_some_and(|contract| {
                    contract
                        .fields
                        .iter()
                        .any(|field| field.contract.is_output())
                })
            {
                return Err(Code::AggregateOutput.reject(
                    "nested native aggregate result fields require a dedicated result contract",
                ));
            }
            if !visiting.insert(identity.clone()) {
                return Err(Code::AggregateField
                    .reject(format!("recursive nested native layout {identity}")));
            }
            let (nested, nested_by_value) = compute_native_layout(layout, architecture, visiting)?;
            visiting.remove(&identity);
            let kind = layout
                .variants
                .iter()
                .find(|variant| architecture.supports(variant.architectures))
                .map(|variant| variant.kind);
            if layout.variants.iter().any(|variant| {
                matches!(
                    (kind, variant.kind),
                    (Some(RawLayoutKind::Sequential), RawLayoutKind::Union)
                        | (Some(RawLayoutKind::Union), RawLayoutKind::Sequential)
                )
            }) {
                return Err(Code::ArchitecturePolicy.reject(format!(
                    "architecture variants disagree on aggregate kind for {identity}"
                )));
            }
            let typ = match kind {
                Some(RawLayoutKind::Sequential) => NativeFieldType::Struct {
                    name: identity,
                    layout: Box::new(nested.clone()),
                    by_value_compatible: nested_by_value,
                },
                Some(RawLayoutKind::Union) => NativeFieldType::Union {
                    name: identity,
                    layout: Box::new(nested.clone()),
                    by_value_compatible: false,
                },
                _ => return Err("nested native aggregate has unknown layout kind".into()),
            };
            Ok((typ, nested.size, nested.alignment))
        }
        RawBaseType::Void => Err(Code::AggregateField.reject("void native aggregate field")),
        RawBaseType::Unknown(reason) => {
            Err(Code::AggregateField.reject(format!("unknown aggregate field type: {reason}")))
        }
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::Unknown,
        } => Err(Code::AggregateField.reject(format!(
            "unsupported aggregate field type {namespace}.{name}"
        ))),
        RawBaseType::Named { kind, .. } => {
            Err(Code::AggregateField.reject(format!("unsupported aggregate field type {kind:?}")))
        }
    }
}

fn native_scalar(scalar: RawScalar) -> Result<NativeScalar, String> {
    Ok(match scalar {
        RawScalar::I8 => NativeScalar::I8,
        RawScalar::Bool8 | RawScalar::U8 => NativeScalar::U8,
        RawScalar::I16 => NativeScalar::I16,
        RawScalar::U16 | RawScalar::Char16 => NativeScalar::U16,
        RawScalar::I32 | RawScalar::Bool32 => NativeScalar::I32,
        RawScalar::U32 => NativeScalar::U32,
        RawScalar::I64 => NativeScalar::I64,
        RawScalar::U64 => NativeScalar::U64,
        RawScalar::F32 => NativeScalar::F32,
        RawScalar::F64 => NativeScalar::F64,
        RawScalar::NativeIsize => NativeScalar::NativeIsize,
        RawScalar::NativeUsize => NativeScalar::NativeUsize,
    })
}

fn native_scalar_size_alignment(
    scalar: NativeScalar,
    architecture: LayoutArchitecture,
) -> (usize, usize) {
    match scalar {
        NativeScalar::I8 | NativeScalar::U8 => (1, 1),
        NativeScalar::I16 | NativeScalar::U16 => (2, 2),
        NativeScalar::I32 | NativeScalar::U32 | NativeScalar::F32 => (4, 4),
        NativeScalar::I64 | NativeScalar::U64 | NativeScalar::F64 => (8, 8),
        NativeScalar::NativeIsize | NativeScalar::NativeUsize => {
            let width = architecture.pointer_size();
            (width, width)
        }
    }
}

fn align_up(value: usize, alignment: usize) -> Result<usize, String> {
    value
        .checked_add(alignment - 1)
        .map(|value| value & !(alignment - 1))
        .ok_or_else(|| "native layout alignment overflow".into())
}

pub(super) fn handle_resource_cleanup(raw: &RawType) -> Cleanup {
    let (namespace, name, cleanup) = match &raw.base {
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::Handle { cleanup },
        } => (namespace, name, cleanup.as_deref()),
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::OpaquePointerHandle,
        } => (namespace, name, None),
        _ => return Cleanup::None,
    };
    if let Some(parsed) = cleanup.and_then(|cleanup| parse_cleanup(cleanup).ok()) {
        return parsed;
    }
    Registry::builtin()
        .ok()
        .and_then(|registry| registry.handle_cleanup_policy(namespace, name))
        .map(crate::win32_contracts::HandleCleanupPolicy::cleanup)
        .unwrap_or(Cleanup::None)
}

fn handle_requires_return_ownership(raw: &RawType) -> bool {
    let RawBaseType::Named {
        namespace,
        name,
        kind: RawNamedKind::Handle { cleanup },
    } = &raw.base
    else {
        return false;
    };
    if cleanup.is_some() {
        return true;
    }
    Registry::builtin().ok().is_some_and(|registry| {
        matches!(
            registry.handle_cleanup_policy(namespace, name),
            Some(crate::win32_contracts::HandleCleanupPolicy::Authoritative { .. })
        )
    })
}

fn compatible_handle_cleanup(raw: &RawType, requested: Cleanup) -> bool {
    let (namespace, name, raii_free) = match &raw.base {
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::Handle { cleanup: raii_free },
        } => (namespace, name, raii_free.as_deref()),
        RawBaseType::Named {
            namespace,
            name,
            kind: RawNamedKind::OpaquePointerHandle,
        } => (namespace, name, None),
        _ => return false,
    };
    if let Some(raii) = raii_free {
        if let Ok(parsed) = parse_cleanup(raii) {
            if parsed == requested {
                return true;
            }
            return namespace == "Windows.Win32.Foundation"
                && name == "HANDLE"
                && requested == Cleanup::FindClose;
        }
        return false;
    }
    let native = handle_resource_cleanup(raw);
    if matches!(
        &raw.base,
        RawBaseType::Named {
            kind: RawNamedKind::OpaquePointerHandle,
            ..
        }
    ) {
        return native != Cleanup::None && native == requested;
    }
    native == Cleanup::None || native == requested
}

fn validate_buffers(parameters: &[ParameterContract]) -> Result<(), Rejection> {
    for (index, parameter) in parameters.iter().enumerate() {
        let Some(buffer) = &parameter.buffer else {
            if matches!(
                parameter.typ,
                ValueType::DataPointer | ValueType::StringPointer(_)
            ) && parameter.direction != Direction::In
            {
                return Err(Code::UnboundedWritablePointer.reject(format!(
                    "writable pointer parameter `{}` has no size relationship",
                    parameter.name
                )));
            }
            continue;
        };
        if let Some(count_index) = buffer.count_parameter {
            let count = parameters.get(count_index).ok_or_else(|| {
                Code::BufferContract.reject(format!(
                    "buffer `{}` references missing count parameter {count_index}",
                    parameter.name
                ))
            })?;
            if count_index == index {
                return Err(Code::BufferContract
                    .reject(format!("buffer `{}` counts itself", parameter.name)));
            }
            if !matches!(
                count.typ,
                ValueType::Scalar(
                    Scalar::U16
                        | Scalar::I16
                        | Scalar::U32
                        | Scalar::I32
                        | Scalar::U64
                        | Scalar::I64
                        | Scalar::NativeUsize
                        | Scalar::NativeIsize
                )
            ) {
                return Err(Code::BufferContract.reject(format!(
                    "buffer `{}` count parameter `{}` is not an integer scalar",
                    parameter.name, count.name
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn enum_definitions(raw: &RawFunction) -> Result<Vec<EnumDefinition>, String> {
    let mut definitions = BTreeMap::<(String, String), EnumDefinition>::new();
    for parameter in &raw.parameters {
        collect_raw_enum(&parameter.typ, &mut definitions)?;
        if let Some(buffer) = &parameter.buffer {
            collect_raw_enum(&buffer.element, &mut definitions)?;
        } else if !parameter.reserved && parameter.direction != RawDirection::Out {
            collect_builder_enums(&parameter.typ, &mut definitions)?;
        }
    }
    collect_raw_enum(&raw.return_type, &mut definitions)?;
    Ok(definitions.into_values().collect())
}

fn collect_builder_enums(
    raw: &RawType,
    definitions: &mut BTreeMap<(String, String), EnumDefinition>,
) -> Result<(), String> {
    let RawBaseType::Named {
        kind: RawNamedKind::NativeStruct { layout },
        ..
    } = &raw.base
    else {
        return Ok(());
    };
    let Some(contract) = Registry::builtin()?
        .layout_contract(layout)?
        .filter(|contract| contract.builder.is_some())
    else {
        return Ok(());
    };
    // Only expose enums for scalar inputs the builder actually accepts.
    for policy in &contract.fields {
        if !matches!(
            policy.contract,
            FieldContract::U16Input { .. }
                | FieldContract::U32Input { .. }
                | FieldContract::I32Input { .. }
        ) {
            continue;
        }
        for variant in &layout.variants {
            if let Some(field) = variant.fields.iter().find(|f| f.name == policy.name) {
                collect_raw_enum(&field.typ, definitions)?;
            }
        }
    }
    Ok(())
}

fn collect_raw_enum(
    raw: &RawType,
    definitions: &mut BTreeMap<(String, String), EnumDefinition>,
) -> Result<(), String> {
    let RawBaseType::Named {
        namespace,
        name,
        kind:
            RawNamedKind::Enum {
                underlying,
                members,
                is_flags,
            },
    } = &raw.base
    else {
        return Ok(());
    };
    let definition = EnumDefinition {
        namespace: namespace.clone(),
        name: name.clone(),
        underlying: map_enum_underlying(*underlying)?,
        members: members
            .iter()
            .map(|member| EnumMember {
                name: member.name.clone(),
                value: member.value,
            })
            .collect(),
        is_flags: *is_flags,
    };
    if let Some(existing) =
        definitions.insert((namespace.clone(), name.clone()), definition.clone())
        && existing != definition
    {
        return Err(format!("enum metadata disagrees for {namespace}.{name}"));
    }
    Ok(())
}

fn map_direction(direction: RawDirection) -> Direction {
    match direction {
        RawDirection::In => Direction::In,
        RawDirection::Out => Direction::Out,
        RawDirection::InOut => Direction::InOut,
    }
}

fn map_constness(constness: crate::win32_metadata::RawConstness) -> Constness {
    match constness {
        crate::win32_metadata::RawConstness::Const => Constness::Const,
        crate::win32_metadata::RawConstness::Mutable => Constness::Mutable,
        crate::win32_metadata::RawConstness::Unspecified => Constness::Unspecified,
        crate::win32_metadata::RawConstness::Mixed => Constness::Mixed,
    }
}

fn raw_native_name(raw: &RawType) -> Option<(String, String)> {
    match &raw.base {
        RawBaseType::Named {
            namespace, name, ..
        } => Some((namespace.clone(), name.clone())),
        RawBaseType::Void | RawBaseType::Scalar(_) | RawBaseType::Unknown(_) => None,
    }
}

fn map_scalar(scalar: RawScalar) -> Scalar {
    match scalar {
        RawScalar::Bool8 => Scalar::Bool8,
        RawScalar::Bool32 => Scalar::Bool32,
        RawScalar::I8 => Scalar::I8,
        RawScalar::U8 => Scalar::U8,
        RawScalar::I16 => Scalar::I16,
        RawScalar::U16 | RawScalar::Char16 => Scalar::U16,
        RawScalar::I32 => Scalar::I32,
        RawScalar::U32 => Scalar::U32,
        RawScalar::I64 => Scalar::I64,
        RawScalar::U64 => Scalar::U64,
        RawScalar::F32 => Scalar::F32,
        RawScalar::F64 => Scalar::F64,
        RawScalar::NativeIsize => Scalar::NativeIsize,
        RawScalar::NativeUsize => Scalar::NativeUsize,
    }
}

fn map_enum_underlying(scalar: RawScalar) -> Result<EnumUnderlying, String> {
    match scalar {
        RawScalar::I8 => Ok(EnumUnderlying::I8),
        RawScalar::U8 => Ok(EnumUnderlying::U8),
        RawScalar::I16 => Ok(EnumUnderlying::I16),
        RawScalar::U16 => Ok(EnumUnderlying::U16),
        RawScalar::I32 => Ok(EnumUnderlying::I32),
        RawScalar::U32 => Ok(EnumUnderlying::U32),
        RawScalar::I64
        | RawScalar::U64
        | RawScalar::NativeIsize
        | RawScalar::NativeUsize
        | RawScalar::F32
        | RawScalar::F64
        | RawScalar::Char16
        | RawScalar::Bool8
        | RawScalar::Bool32 => {
            Err("enum underlying type is not representable as a JS number enum".into())
        }
    }
}

fn scalar_abi(scalar: Scalar) -> AbiType {
    match scalar {
        Scalar::Bool8 => AbiType::U8,
        Scalar::Bool32 => AbiType::Bool32,
        Scalar::I8 => AbiType::I8,
        Scalar::U8 => AbiType::U8,
        Scalar::I16 => AbiType::I16,
        Scalar::U16 => AbiType::U16,
        Scalar::I32 => AbiType::I32,
        Scalar::U32 => AbiType::U32,
        Scalar::I64 => AbiType::I64,
        Scalar::U64 => AbiType::U64,
        Scalar::F32 => AbiType::F32,
        Scalar::F64 => AbiType::F64,
        Scalar::NativeIsize => AbiType::I64,
        Scalar::NativeUsize => AbiType::U64,
    }
}

fn enum_abi(underlying: EnumUnderlying) -> AbiType {
    match underlying {
        EnumUnderlying::I8 => AbiType::I8,
        EnumUnderlying::U8 => AbiType::U8,
        EnumUnderlying::I16 => AbiType::I16,
        EnumUnderlying::U16 => AbiType::U16,
        EnumUnderlying::I32 => AbiType::I32,
        EnumUnderlying::U32 => AbiType::U32,
    }
}

fn map_buffer_element(raw: &RawType) -> Result<(usize, usize), Rejection> {
    match (&raw.base, raw.pointer_depth) {
        (RawBaseType::Scalar(scalar), 0) => {
            let size = element_size(*scalar);
            Ok((size, size.min(8)))
        }
        (
            RawBaseType::Named {
                kind: RawNamedKind::Enum { underlying, .. },
                ..
            },
            0,
        ) => {
            let _ = map_enum_underlying(*underlying)?;
            let size = element_size(*underlying);
            Ok((size, size.min(8)))
        }
        (
            RawBaseType::Named {
                kind: RawNamedKind::Handle { .. },
                ..
            },
            0,
        ) => Ok((8, 8)),
        (
            RawBaseType::Named {
                namespace,
                name,
                kind: RawNamedKind::NativeStruct { layout },
            },
            0,
        ) => {
            let layout = validate_native_layout(namespace, name, layout)?;
            if !layout.output_fields.is_empty() {
                return Err(Code::BufferContract.reject(
                    "native buffer element with owned aggregate result fields requires a dedicated contract"
                ));
            }
            if super::shared::metadata::layout_contains_pointers(&layout) {
                return Err(Code::BufferContract.reject(
                    "pointer-bearing native buffer element requires retained per-element ownership",
                ));
            }
            if layout.x64.size != layout.arm64.size
                || layout.x64.alignment != layout.arm64.alignment
            {
                return Err(Code::BufferContract
                    .reject("native buffer element layout differs between x64 and ARM64"));
            }
            Ok((layout.x64.size, layout.x64.alignment))
        }
        (
            RawBaseType::Named {
                kind: RawNamedKind::Guid,
                ..
            },
            0,
        ) => Ok((16, 4)),
        _ => {
            Err(Code::BufferContract.reject("native buffer element has no validated fixed layout"))
        }
    }
}

fn element_size(scalar: RawScalar) -> usize {
    match scalar {
        RawScalar::Bool8 | RawScalar::I8 | RawScalar::U8 => 1,
        RawScalar::I16 | RawScalar::U16 | RawScalar::Char16 => 2,
        RawScalar::I32 | RawScalar::U32 | RawScalar::F32 | RawScalar::Bool32 => 4,
        RawScalar::I64
        | RawScalar::U64
        | RawScalar::F64
        | RawScalar::NativeIsize
        | RawScalar::NativeUsize => 8,
    }
}

fn parse_cleanup(value: &str) -> Result<Cleanup, Rejection> {
    match value {
        "CloseHandle" => Ok(Cleanup::CloseHandle),
        "RegCloseKey" => Ok(Cleanup::RegCloseKey),
        "LocalFree" => Ok(Cleanup::LocalFree),
        "GlobalFree" => Ok(Cleanup::GlobalFree),
        "FreeLibrary" => Ok(Cleanup::FreeLibrary),
        "CloseServiceHandle" => Ok(Cleanup::CloseServiceHandle),
        "CoTaskMemFree" => Ok(Cleanup::CoTaskMemFree),
        "CredFree" => Ok(Cleanup::CredFree),
        "closesocket" => Ok(Cleanup::CloseSocket),
        "FindClose" => Ok(Cleanup::FindClose),
        "DestroyWindow" => Ok(Cleanup::DestroyWindow),
        "DestroyIcon" => Ok(Cleanup::DestroyIcon),
        "DestroyMenu" => Ok(Cleanup::DestroyMenu),
        "DeleteObject" => Ok(Cleanup::DeleteObject),
        "DeleteDC" => Ok(Cleanup::DeleteDC),
        "CertCloseStore" => Ok(Cleanup::CertCloseStore),
        "UnmapViewOfFile" => Ok(Cleanup::UnmapViewOfFile),
        "NetApiBufferFree" => Ok(Cleanup::NetApiBufferFree),
        "GdipDeleteGraphics" => Ok(Cleanup::GdipDeleteGraphics),
        "GdipDisposeImage" => Ok(Cleanup::GdipDisposeImage),
        "GdipDeletePen" => Ok(Cleanup::GdipDeletePen),
        "GdipDeleteBrush" => Ok(Cleanup::GdipDeleteBrush),
        "GdipDeletePath" => Ok(Cleanup::GdipDeletePath),
        "GdipDeletePathIter" => Ok(Cleanup::GdipDeletePathIter),
        "GdipDeleteMatrix" => Ok(Cleanup::GdipDeleteMatrix),
        "GdipDeleteRegion" => Ok(Cleanup::GdipDeleteRegion),
        "GdipDeleteFont" => Ok(Cleanup::GdipDeleteFont),
        "GdipDeleteFontFamily" => Ok(Cleanup::GdipDeleteFontFamily),
        "GdipDeleteStringFormat" => Ok(Cleanup::GdipDeleteStringFormat),
        "GdipDisposeImageAttributes" => Ok(Cleanup::GdipDisposeImageAttributes),
        "GdipDeleteCustomLineCap" => Ok(Cleanup::GdipDeleteCustomLineCap),
        "GdipDeleteCachedBitmap" => Ok(Cleanup::GdipDeleteCachedBitmap),
        "GdipDeleteEffect" => Ok(Cleanup::GdipDeleteEffect),
        other => Err(Code::Cleanup.reject(format!("unsupported native cleanup `{other}`"))),
    }
}

fn validate_module(module: &str) -> Result<(), String> {
    let lower = module.to_ascii_lowercase();
    if module.is_empty()
        || !(lower.ends_with(".dll") || lower.ends_with(".drv"))
        || module
            .chars()
            .any(|character| matches!(character, '/' | '\\' | ':'))
    {
        return Err(format!("module `{module}` is not a bare System32 DLL name"));
    }
    Ok(())
}
