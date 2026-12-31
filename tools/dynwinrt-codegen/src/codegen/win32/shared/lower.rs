// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Language-neutral Flat Win32 function & runtime-plan lowering.
//!
//! Converts validated `RawApis` / `FunctionContract` records into
//! `LoweredApis` / `LoweredFunction` (including `CallContract` upgrade,
//! `count_buffer_relations`, `RuntimePlan`, result-delivery classification,
//! and OVERLAPPED async I/O detection) with zero language-specific naming or
//! surface-type concepts.

use std::collections::{BTreeMap, BTreeSet};

use crate::win32_contracts::{FunctionEffect, Registry};
use crate::win32_metadata::{
    RawApis, RawBaseType, RawBufferSize, RawCallingConvention, RawDirection, RawFunction,
    RawNamedKind, RawParameter, RawScalar,
};

use super::super::model;
use super::ir::{
    AbiType, AsyncIoKind, AsyncIoRole, Cleanup, Delivery, Direction, FunctionContract, LoweredApis,
    LoweredAsyncFunction, LoweredFunction, LoweredInput, LoweredOutput, LoweredParameter,
    LoweredResultDelivery, LoweredReturn, OmissionCode, ParameterContract, ResultContract,
    ResultOwnership, ResultPolicy, ResultTarget, RuntimeParameter, RuntimePlan, ValueType,
};

pub(crate) fn lower_apis(raw: &RawApis) -> LoweredApis {
    let mut async_functions = Vec::new();
    let mut enumerations = Vec::new();
    let mut specialized_names = BTreeSet::new();
    for function in &raw.functions {
        let candidates = raw
            .functions
            .iter()
            .filter(|candidate| candidate.name == function.name)
            .collect::<Vec<_>>();
        if let [function] = candidates.as_slice() {
            if let Some(lowered) = model::validate_enumeration(function) {
                specialized_names.insert(function.name.clone());
                enumerations.push(lowered);
            } else if let Some(lowered) = detect_async_function(function) {
                specialized_names.insert(function.name.clone());
                async_functions.push(lowered);
            }
        }
    }
    let sync_raw = RawApis {
        namespace: raw.namespace.clone(),
        class_name: raw.class_name.clone(),
        functions: raw
            .functions
            .iter()
            .filter(|function| !specialized_names.contains(&function.name))
            .cloned()
            .collect(),
        constants: Vec::new(),
    };
    let (contracts, mut omitted) = model::validate_apis(&sync_raw);
    let mut functions = Vec::new();
    for contract in contracts {
        match lower_function(&contract) {
            Ok(function) => functions.push(function),
            Err(error) => omitted.push(error.omit(format!(
                "{}.{}::{}",
                raw.namespace, raw.class_name, contract.name
            ))),
        }
    }
    LoweredApis {
        namespace: raw.namespace.clone(),
        class_name: raw.class_name.clone(),
        functions,
        enumerations,
        async_functions,
        omitted,
    }
}

pub(crate) fn detect_async_function(function: &RawFunction) -> Option<LoweredAsyncFunction> {
    let registry = Registry::builtin().ok()?;
    let entry = registry.function_entry(function)?;
    registry.function_policy(function).ok()?;
    let kind = entry.contracts.iter().find_map(|effect| match effect {
        FunctionEffect::OverlappedIo { operation, .. } => Some(*operation),
        _ => None,
    })?;
    if function.calling_convention != RawCallingConvention::System
        || function.variadic
        || function.return_type.pointer_depth != 0
        || !function.architectures.x64
        || !function.architectures.arm64
        || !function.supports_last_error
        || !matches!(
            function.return_type.base,
            RawBaseType::Scalar(RawScalar::Bool32)
        )
    {
        return None;
    }
    // The registry has already checked role order and exact arity.
    kind.roles()
        .iter()
        .zip(&function.parameters)
        .all(|(&role, parameter)| valid_io_parameter(kind, role, parameter))
        .then(|| LoweredAsyncFunction {
            metadata_name: function.name.clone(),
            kind,
        })
}

fn valid_io_parameter(kind: AsyncIoKind, role: AsyncIoRole, p: &RawParameter) -> bool {
    use AsyncIoRole::*;
    use RawDirection::{In, InOut, Out};
    let shape = |direction, depth, nullable| {
        p.direction == direction && p.typ.pointer_depth == depth && p.nullable == nullable
    };
    let base = &p.typ.base;
    match role {
        File | Pipe | Directory => {
            shape(In, 0, false)
                && matches!(base,
            RawBaseType::Named { namespace, name, kind: RawNamedKind::Handle { .. } }
                if namespace == "Windows.Win32.Foundation" && name == "HANDLE")
        }
        Buffer => {
            let Some(RawBufferSize::ByteCountParam(index)) = p.buffer.as_ref().map(|b| &b.size)
            else {
                return false;
            };
            if kind.roles().get(*index) != Some(&Count) {
                return false;
            }
            match kind {
                AsyncIoKind::Read => {
                    shape(Out, 1, true) && matches!(base, RawBaseType::Scalar(RawScalar::U8))
                }
                AsyncIoKind::Write => {
                    shape(In, 1, true) && matches!(base, RawBaseType::Scalar(RawScalar::U8))
                }
                AsyncIoKind::ReadDirectoryChanges => {
                    shape(Out, 1, false) && matches!(base, RawBaseType::Void)
                }
                AsyncIoKind::ConnectNamedPipe => false,
            }
        }
        Count => shape(In, 0, false) && matches!(base, RawBaseType::Scalar(RawScalar::U32)),
        Subtree => shape(In, 0, false) && matches!(base, RawBaseType::Scalar(RawScalar::Bool32)),
        Filter => {
            shape(In, 0, false)
                && matches!(base,
            RawBaseType::Named { namespace, name, kind: RawNamedKind::Enum { underlying: RawScalar::U32, is_flags: true, .. } }
                if namespace == "Windows.Win32.Storage.FileSystem" && name == "FILE_NOTIFY_CHANGE")
        }
        Transferred => shape(Out, 1, true) && matches!(base, RawBaseType::Scalar(RawScalar::U32)),
        Overlapped => {
            shape(InOut, 1, true)
                && matches!(base,
            RawBaseType::Named { namespace, name, kind: RawNamedKind::NativeStruct { .. } }
                if namespace == "Windows.Win32.System.IO" && name == "OVERLAPPED")
        }
        NullCompletionRoutine => {
            shape(In, 0, true)
                && matches!(base,
            RawBaseType::Named { namespace, name, kind: RawNamedKind::FunctionPointer }
                if namespace == "Windows.Win32.System.IO" && name == "LPOVERLAPPED_COMPLETION_ROUTINE")
        }
    }
}

pub(crate) fn count_buffer_relations(
    contract: &FunctionContract,
) -> Result<BTreeMap<usize, usize>, String> {
    let mut relations = BTreeMap::new();
    for (buffer_index, parameter) in contract.parameters.iter().enumerate() {
        let Some(count_index) = parameter
            .buffer
            .as_ref()
            .and_then(|buffer| buffer.count_parameter)
        else {
            continue;
        };
        if let Some(existing) = relations.insert(count_index, buffer_index)
            && existing != buffer_index
        {
            return Err(format!(
                "count parameter {} controls multiple buffers; grouped buffer projection is not implemented",
                contract.parameters[count_index].name
            ));
        }
    }
    Ok(relations)
}

pub(crate) fn should_surface_input(parameter: &ParameterContract, is_buffer_count: bool) -> bool {
    if parameter.reserved
        || parameter.fixed_iid.is_some()
        || is_buffer_count
        || matches!(parameter.typ, ValueType::NullPointer)
    {
        return false;
    }
    parameter.buffer.is_some()
        || matches!(
            &parameter.typ,
            ValueType::NativeStructPointer { .. } | ValueType::NativeUnionPointer { .. }
        )
        || matches!(parameter.typ, ValueType::NativeStruct { .. })
        || matches!(parameter.typ, ValueType::ScalarPointer { .. })
        || matches!(parameter.typ, ValueType::GuidPointer)
        || matches!(parameter.direction, Direction::In | Direction::InOut)
}

pub(crate) fn classify_result_delivery(
    typ: &ValueType,
    nullable_owned_string: bool,
    result: &ResultContract,
) -> LoweredResultDelivery {
    if matches!(typ, ValueType::OwnedStringOut(_)) {
        return LoweredResultDelivery::OwnedString {
            nullable: nullable_owned_string,
        };
    }
    let delivered = || {
        result.policies().filter_map(|policy| match policy {
            ResultPolicy::Defined {
                ownership,
                delivery: Delivery::Deliver,
            } => Some(ownership),
            _ => None,
        })
    };
    if delivered().any(|ownership| matches!(ownership, ResultOwnership::OwnedCom { .. })) {
        return LoweredResultDelivery::OwnedCom;
    }
    let owns = delivered().any(|ownership| matches!(ownership, ResultOwnership::Owned { .. }));
    let borrows = delivered().any(|ownership| matches!(ownership, ResultOwnership::Borrowed {}));
    let aliases =
        delivered().any(|ownership| matches!(ownership, ResultOwnership::AliasInput { .. }));
    let handle_name = typ.handle_name();
    if aliases || (owns && borrows) {
        LoweredResultDelivery::ResourceOrHandle { handle_name }
    } else if owns {
        LoweredResultDelivery::Resource { handle_name }
    } else {
        LoweredResultDelivery::Value
    }
}

pub(in crate::codegen::win32) fn lower_function(
    contract: &FunctionContract,
) -> Result<LoweredFunction, model::Rejection> {
    model::validate_call_contract(contract)?;
    let count_buffers =
        count_buffer_relations(contract).map_err(|e| OmissionCode::BufferContract.reject(e))?;
    let mut parameters = Vec::<LoweredParameter>::new();
    let mut native_surface = vec![None; contract.parameters.len()];
    let mut inputs = Vec::<LoweredInput>::new();
    let mut runtime_parameters = Vec::<RuntimeParameter>::new();

    for (index, parameter) in contract.parameters.iter().enumerate() {
        let is_buffer_count = count_buffers.contains_key(&index);
        if should_surface_input(parameter, is_buffer_count) {
            let surface_index = parameters.len();
            let minimum_bytes = parameter
                .buffer
                .as_ref()
                .and_then(|buffer| {
                    buffer.constant_count.map(|count| {
                        count.checked_mul(buffer.element_size).ok_or_else(|| {
                            OmissionCode::BufferContract.reject(format!(
                                "buffer `{}` fixed size overflows usize",
                                parameter.name
                            ))
                        })
                    })
                })
                .transpose()?
                .or(matches!(parameter.typ, ValueType::GuidPointer).then_some(16));
            parameters.push(LoweredParameter {
                native_parameter_index: index,
                raw_name: parameter.name.clone(),
                typ: parameter.typ.clone(),
                direction: parameter.direction,
                constness: parameter.constness,
                nullable: parameter.nullable,
                raw_handle_input: parameter.raw_handle_input,
                requires_managed_resource: parameter.consumes_resource
                    || contract.call_contract.retains_input(index),
                resource_cleanup: parameter.resource_cleanup,
                null_null_terminated: parameter.null_null_terminated,
                minimum_bytes,
                alignment: parameter
                    .buffer
                    .as_ref()
                    .map(|buffer| buffer.element_alignment)
                    .or(matches!(parameter.typ, ValueType::GuidPointer).then_some(4)),
            });
            native_surface[index] = Some(surface_index);
        }
    }

    for (index, parameter) in contract.parameters.iter().enumerate() {
        let reserved_pointer =
            parameter.reserved && matches!(parameter.typ, ValueType::DataPointer);
        let surface_index = native_surface[index];

        let runtime = if let ValueType::NativeStruct { layout } = &parameter.typ {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: false,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: Some(layout.clone()),
                pointee_aggregate: None,
            }
        } else if let ValueType::NativeStructPointer { layout }
        | ValueType::NativeUnionPointer { layout } = &parameter.typ
        {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: (parameter.direction != Direction::In
                    && !layout.output_fields.is_empty())
                .then(|| layout.clone()),
            }
        } else if matches!(
            parameter.typ,
            ValueType::ScalarPointer { .. }
                | ValueType::GuidPointer
                | ValueType::StringPointerPointer(_)
        ) || parameter.buffer.is_some()
        {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if matches!(parameter.typ, ValueType::NullPointer) || reserved_pointer {
            RuntimeParameter {
                abi: AbiType::Pointer,
                direction: Direction::In,
                nullable: true,
                cleanup: Cleanup::None,
                consumes_resource: false,
                resource_cleanup: Cleanup::None,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else if parameter.pointer_depth == 0 {
            RuntimeParameter {
                abi: parameter.abi,
                direction: Direction::In,
                nullable: parameter.nullable,
                cleanup: Cleanup::None,
                consumes_resource: parameter.consumes_resource,
                resource_cleanup: parameter.resource_cleanup,
                aggregate: None,
                pointee_aggregate: None,
            }
        } else {
            RuntimeParameter {
                abi: parameter.abi,
                direction: parameter.direction,
                nullable: parameter.nullable,
                cleanup: parameter.cleanup,
                consumes_resource: parameter.consumes_resource,
                resource_cleanup: if matches!(parameter.direction, Direction::In | Direction::InOut)
                {
                    parameter.resource_cleanup
                } else {
                    Cleanup::None
                },
                aggregate: None,
                pointee_aggregate: None,
            }
        };

        if matches!(runtime.direction, Direction::In | Direction::InOut) {
            let expression = if let Some(mut iid) = parameter.fixed_iid {
                // GUID memory order is little-endian for Data1, Data2 and Data3 only.
                iid[..4].reverse();
                iid[4..6].reverse();
                iid[6..8].reverse();
                LoweredInput::FixedIid(iid)
            } else if parameter.reserved {
                if runtime.abi == AbiType::Pointer {
                    LoweredInput::NullPointer
                } else {
                    LoweredInput::Zero(runtime.abi)
                }
            } else if let ValueType::NativeStruct { layout } = &parameter.typ {
                LoweredInput::NativeAggregate {
                    surface_index: surface_index.ok_or_else(|| {
                        format!(
                            "native aggregate parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    layout: layout.clone(),
                    nullable: false,
                    by_value: true,
                }
            } else if let ValueType::NativeStructPointer { layout }
            | ValueType::NativeUnionPointer { layout } = &parameter.typ
            {
                LoweredInput::NativeAggregate {
                    surface_index: surface_index.ok_or_else(|| {
                        format!(
                            "native aggregate parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    layout: layout.clone(),
                    nullable: parameter.nullable,
                    by_value: false,
                }
            } else if let ValueType::ScalarPointer { scalar } = parameter.typ {
                LoweredInput::ScalarPointer {
                    surface_index: surface_index.ok_or_else(|| {
                        format!(
                            "scalar pointer parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    scalar,
                    nullable: parameter.nullable,
                }
            } else if let ValueType::ComInterface { iid, .. } = &parameter.typ {
                LoweredInput::ComInterface {
                    surface_index: surface_index.ok_or_else(|| {
                        format!(
                            "COM interface parameter `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    iid: iid.clone(),
                    call_scoped: parameter.call_scoped_com_input,
                }
            } else if let ValueType::StringPointerPointer(encoding) = parameter.typ {
                LoweredInput::StringPointerPointer {
                    surface_index: surface_index.ok_or_else(|| {
                        format!(
                            "string pointer slot `{}` has no projected input",
                            parameter.name
                        )
                    })?,
                    encoding,
                    nullable: parameter.nullable,
                }
            } else if matches!(parameter.typ, ValueType::NullPointer) {
                LoweredInput::NullPointer
            } else if let Some(buffer_index) = count_buffers.get(&index).copied() {
                let buffer = &contract.parameters[buffer_index];
                let buffer_surface = native_surface[buffer_index]
                    .ok_or_else(|| format!("buffer `{}` has no projected input", buffer.name))?;
                let buffer_contract = buffer.buffer.as_ref().expect("count relation");
                LoweredInput::BufferLength {
                    surface_index: buffer_surface,
                    divisor: if buffer_contract.count_is_bytes {
                        1
                    } else {
                        buffer_contract.element_size
                    },
                    abi: parameter.abi,
                }
            } else {
                let surface = surface_index.ok_or_else(|| {
                    format!(
                        "input parameter `{}` has no projected input",
                        parameter.name
                    )
                })?;
                LoweredInput::Surface {
                    surface_index: surface,
                    native_parameter_index: index,
                }
            };
            inputs.push(expression);
        }

        runtime_parameters.push(runtime);
    }

    let mut runtime = RuntimePlan {
        dll: contract.dll.clone(),
        entry_point: contract.entry_point.clone(),
        parameters: runtime_parameters,
        return_abi: contract.return_abi,
        return_aggregate: contract.return_aggregate.clone(),
        return_cleanup: contract.return_cleanup,
        success_rule: contract.success_rule,
        capture_last_error: contract.capture_last_error,
        calling_convention: contract.calling_convention,
        call_contract: contract.call_contract.clone(),
    };
    // Caller-owned aggregates remain physical inputs, but their declared field
    // results must survive lowering without inventing native output cells.
    let shape = runtime.signature_shape(64);
    for (index, parameter) in contract.parameters.iter().enumerate() {
        if let ValueType::NativeStructPointer { layout } | ValueType::NativeUnionPointer { layout } =
            &parameter.typ
            && parameter.direction != Direction::In
            && shape.parameters[index].result_fields.len() != layout.output_fields.len()
        {
            return Err("win32.contract-shape-conflict: aggregate result fields were lost during physical pointer lowering".into());
        }
    }
    runtime.call_contract = contract
        .call_contract
        .upgrade_metadata(&shape)
        .map_err(|error| error.to_string())?;
    if contract.call_contract.version == dynwinrt_win32_contracts::LEGACY_VERSION {
        for result in &mut runtime.call_contract.results {
            if matches!(result.target, ResultTarget::AggregateField { .. }) {
                result.on_failure = ResultPolicy::Undefined {};
            }
        }
    }
    for evidence in &contract.result_contracts {
        let result = runtime
            .call_contract
            .results
            .iter_mut()
            .find(|result| result.target == evidence.target)
            .ok_or("win32.contract-shape-conflict: result evidence does not target a declared native result")?;
        *result = evidence.clone();
    }
    runtime
        .call_contract
        .validate_signature(&shape)
        .map_err(|error| error.to_string())?;

    let outputs = contract
        .parameters
        .iter()
        .zip(&runtime.parameters)
        .enumerate()
        .filter(|(_, (_, parameter))| parameter.direction != Direction::In)
        .enumerate()
        .map(|(output_index, (index, (parameter, _)))| {
            let result = runtime
                .call_contract
                .result(ResultTarget::Parameter { index })
                .expect("validated native output policy");
            let delivery = classify_result_delivery(&parameter.typ, parameter.nullable, result);
            LoweredOutput {
                native_parameter_index: index,
                raw_name: parameter.name.clone(),
                typ: parameter.typ.clone(),
                nullable: parameter.nullable,
                output_index,
                delivery,
                may_be_unavailable: result.may_be_unavailable(),
            }
        })
        .collect::<Vec<_>>();
    let return_policy = runtime.call_contract.result(ResultTarget::Return {});
    let return_may_be_unavailable = return_policy.is_some_and(ResultContract::may_be_unavailable);
    let return_value = contract.return_type.as_ref().map(|typ| {
        let result = return_policy.expect("validated native return policy");
        let delivery = classify_result_delivery(typ, false, result);
        LoweredReturn {
            typ: typ.clone(),
            delivery,
            may_be_unavailable: return_may_be_unavailable,
        }
    });

    Ok(LoweredFunction {
        contract: contract.clone(),
        parameters,
        inputs,
        runtime,
        outputs,
        return_value,
        return_may_be_unavailable,
    })
}

pub(crate) fn simple_scalar_inputs(runtime: &RuntimePlan) -> bool {
    runtime.parameters.len() <= 2
        && runtime.parameters.iter().all(|p| {
            p.direction == Direction::In
                && !p.nullable
                && !p.consumes_resource
                && p.resource_cleanup == Cleanup::None
                && p.cleanup == Cleanup::None
                && p.aggregate.is_none()
                && p.pointee_aggregate.is_none()
                && matches!(
                    p.abi,
                    AbiType::I32 | AbiType::U32 | AbiType::I64 | AbiType::U64 | AbiType::Bool32
                )
        })
}

pub(crate) fn direct_scalar_return_delivery_guaranteed(runtime: &RuntimePlan) -> bool {
    if runtime.return_aggregate.is_some() || runtime.return_cleanup != Cleanup::None {
        return false;
    }
    let Some(return_abi) = runtime.return_abi else {
        return true;
    };
    runtime
        .call_contract
        .guarantees_scalar_return(return_abi.native_type())
}
