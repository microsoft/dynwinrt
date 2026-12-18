// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Strict `.pyi` stub renderer (`mypy --strict` + `pyright`) for Python Flat
//! Win32 bindings.
//!
//! Public stubs import ONLY from `dynwinrt.win32` (plus `dynwinrt` /
//! `dynwinrt.com.abi` when a function borrows a COM interface parameter) and
//! NEVER expose `dynwinrt.win32.abi` or `dynwinrt.win32.unsafe`.

use std::collections::{BTreeMap, BTreeSet};

use super::super::shared::metadata::handle_input_family;
use super::ir::{
    AsyncIoKind, EnumDefinition, NativeBuilderFieldKind, NativeFieldType, NativeLayout,
    NativeOutputFieldKind, NativeScalar, PodFieldSemantics, PyConstant, PyConstantValue,
    PyFunction, PyInputExpression, PyNativeBuilder, PyOpaqueLayout, PyPodField, PyPodStruct,
    PyProjectedApis, PyReturnShape, PySurfaceType,
};
use super::naming::{is_runtime_shared_handle, py_enum_member_name, py_subsystem_initializer_name};
use super::render::{
    collect_handles, collect_subsystems, enumeration_signature, export_names, find_native_builder,
    layout_symbol_map,
};

pub(crate) fn render_pyi(apis: &PyProjectedApis) -> String {
    let handles = collect_handles(apis);
    let shared_handles: Vec<&String> = handles
        .iter()
        .filter(|h| is_runtime_shared_handle(h))
        .collect();
    let local_handles: Vec<&String> = handles
        .iter()
        .filter(|h| !is_runtime_shared_handle(h))
        .collect();
    let subsystems = collect_subsystems(apis);
    let symbols = layout_symbol_map(apis);

    let has_flags_enum = apis.enums.iter().any(|e| e.is_flags);
    let has_plain_enum = apis.enums.iter().any(|e| !e.is_flags);

    // Render body first so header imports and type aliases are strictly driven
    // by actual usage (zero `reportUnusedImport` under strict Pyright).
    let mut body = String::new();

    // Namespace-local handle brands
    if !local_handles.is_empty() {
        for handle in &local_handles {
            body.push_str(&format!("{handle} = _dw_NewType({handle:?}, int)\n"));
        }
        body.push('\n');
    }

    // Subsystem initializers
    for subsystem in &subsystems {
        let init_name = py_subsystem_initializer_name(*subsystem);
        body.push_str(&format!(
            "def {init_name}() -> _DynWin32SubsystemContext: ...\n"
        ));
    }
    if !subsystems.is_empty() {
        body.push('\n');
    }

    // Enums
    for definition in &apis.enums {
        render_enum_pyi(&mut body, definition);
    }

    // Layouts: builders, POD structs, opaque structs
    for (symbol, layout) in &apis.native_layouts {
        if let Some(builder) = find_native_builder(apis, layout) {
            render_native_builder_pyi(&mut body, symbol, layout, builder, &handles);
        } else if let Some(pod) = apis.pod_structs.get(symbol) {
            render_pod_struct_pyi(&mut body, symbol, pod, &handles);
        } else if let Some(opaque) = apis.opaque_layouts.get(symbol) {
            render_opaque_layout_pyi(&mut body, layout, opaque);
        }
    }

    // Constants
    if !apis.constants.is_empty() {
        for constant in &apis.constants {
            body.push_str(&render_constant_pyi(constant, &handles));
        }
        body.push('\n');
    }

    // Structured result dataclasses
    for function in &apis.functions {
        if let PyReturnShape::Structured {
            class_name,
            status,
            return_value,
            return_may_be_unavailable,
            outputs,
            last_error,
        } = &function.return_shape
        {
            let return_layout_symbol = function
                .runtime
                .return_aggregate
                .as_ref()
                .and_then(|layout| symbols.get(&(layout.namespace.clone(), layout.name.clone())))
                .map(String::as_str);
            body.push_str(&format!(
                "@_dw_final\n@_dw_dataclass(frozen=True, slots=True)\nclass {class_name}:\n"
            ));
            let mut has_fields = false;
            if *status {
                let typ = if *return_may_be_unavailable {
                    "int | None"
                } else {
                    "int"
                };
                body.push_str(&format!("    status: {typ}\n"));
                has_fields = true;
            } else if let Some((typ, _)) = return_value {
                let field_type = pyi_result_type(
                    typ,
                    *return_may_be_unavailable,
                    return_layout_symbol,
                    &handles,
                );
                body.push_str(&format!("    result: {field_type}\n"));
                has_fields = true;
            }
            for output in outputs {
                let field_type =
                    pyi_result_type(&output.typ, output.may_be_unavailable, None, &handles);
                body.push_str(&format!("    {}: {field_type}\n", output.name));
                has_fields = true;
            }
            if *last_error {
                body.push_str("    last_error: int\n");
                has_fields = true;
            }
            if !has_fields {
                body.push_str("    pass\n");
            }
            body.push('\n');
        }
    }

    // Functions
    for function in &apis.functions {
        render_function_pyi(&mut body, function, &symbols, &handles);
    }

    for f in &apis.enumerations {
        let signature = enumeration_signature(f, &symbols);
        body.push_str(&format!("def {}{signature}: ...\n", f.name));
    }

    // Async I/O functions
    for function in &apis.async_functions {
        let handle_type = if handles.contains("HANDLE") {
            "_DynWin32Resource[HANDLE]"
        } else {
            "_DynWin32Resource[_dw_Any]"
        };
        let (handle, rest, result) = match function.kind {
            AsyncIoKind::Read => (
                "file",
                ", buffer: _WritableBuffer, offset: _dw_SupportsIndex = ...",
                "int",
            ),
            AsyncIoKind::Write => (
                "file",
                ", buffer: _Buffer, offset: _dw_SupportsIndex = ...",
                "int",
            ),
            AsyncIoKind::ConnectNamedPipe => ("pipe", "", "None"),
            AsyncIoKind::ReadDirectoryChanges => (
                "directory",
                ", buffer: _WritableBuffer, watch_subtree: bool, notify_filter: _dw_SupportsIndex",
                "tuple[int, bool]",
            ),
        };
        body.push_str(&format!(
            "async def {}({handle}: {handle_type}{rest}) -> {result}: ...\n",
            function.py_name
        ));
    }

    // Explicit __all__ literal so underscore-prefixed Win32 SDK constants (e.g.
    // `_WIN32_MAXVER`) are recognized as public exports by Pyright strict.
    let exports = export_names(apis);
    body.push_str("\n__all__ = [\n");
    for name in &exports {
        body.push_str(&format!("    {name:?},\n"));
    }
    body.push_str("]\n");

    // Prepend only referenced helper aliases.
    let needs_buffer_alias = body.contains("_Buffer");
    let needs_immutable_buffer = body.contains("_ImmutableBuffer");
    let needs_writable_buffer = body.contains("_WritableBuffer");
    let needs_guid = body.contains("_GuidLike") || body.contains("_WinGUID");
    let needs_com = body.contains("_ComInput");

    let mut aliases = String::new();
    if needs_buffer_alias {
        aliases.push_str(
            "if sys.version_info >= (3, 12):\n\
             \x20   from collections.abc import Buffer as _Buffer\n\
             else:\n\
             \x20   _Buffer: _dw_TypeAlias = bytes | bytearray | memoryview\n\n",
        );
    }
    if needs_immutable_buffer {
        aliases.push_str("_ImmutableBuffer: _dw_TypeAlias = bytes | memoryview\n\n");
    }
    if needs_writable_buffer {
        aliases.push_str("_WritableBuffer: _dw_TypeAlias = bytearray | memoryview\n\n");
    }
    if needs_guid {
        aliases.push_str("_GuidLike: _dw_TypeAlias = _WinGUID | _dw_UUID | str\n\n");
    }
    if needs_com {
        aliases.push_str(
            "class _ComObjectWrapper(_dw_Protocol):\n\
             \x20   @property\n\
             \x20   def _obj(self) -> _DynComValue | _DynWinRTValue: ...\n\n\
             _ComInput: _dw_TypeAlias = _DynWinRTValue | _DynComValue | _ComObjectWrapper\n\n",
        );
    }

    let full_probe = format!("{aliases}{body}");
    let mut out = String::with_capacity(full_probe.len() + 512);
    out.push_str("# Generated by dynwinrt-codegen — do not edit\n");
    out.push_str("from __future__ import annotations\n\n");

    if full_probe.contains("sys.version_info") {
        out.push_str("import sys\n");
    }
    if full_probe.contains("_dw_Sequence") {
        out.push_str("from collections.abc import Sequence as _dw_Sequence\n");
    }
    if full_probe.contains("_dw_dataclass") {
        out.push_str("from dataclasses import dataclass as _dw_dataclass\n");
    }
    if has_flags_enum || has_plain_enum {
        let mut enum_items = Vec::new();
        if has_flags_enum {
            enum_items.push("KEEP as _dw_KEEP");
        }
        if has_plain_enum {
            enum_items.push("IntEnum as _dw_IntEnum");
        }
        if has_flags_enum {
            enum_items.push("IntFlag as _dw_IntFlag");
        }
        out.push_str(&format!("from enum import {}\n", enum_items.join(", ")));
    }
    if full_probe.contains("_dw_TracebackType") {
        out.push_str("from types import TracebackType as _dw_TracebackType\n");
    }

    let mut typing_items = Vec::new();
    for (needle, spec) in [
        ("_dw_Any", "Any as _dw_Any"),
        ("_dw_Final", "Final as _dw_Final"),
        ("_dw_Literal", "Literal as _dw_Literal"),
        ("_dw_NewType", "NewType as _dw_NewType"),
        ("_dw_Protocol", "Protocol as _dw_Protocol"),
        ("_dw_Self", "Self as _dw_Self"),
        ("_dw_SupportsIndex", "SupportsIndex as _dw_SupportsIndex"),
        ("_dw_TypeAlias", "TypeAlias as _dw_TypeAlias"),
        ("_dw_final", "final as _dw_final"),
        ("_dw_overload", "overload as _dw_overload"),
    ] {
        if full_probe.contains(needle) {
            typing_items.push(spec);
        }
    }
    if !typing_items.is_empty() {
        out.push_str(&format!("from typing import {}\n", typing_items.join(", ")));
    }
    if full_probe.contains("_dw_UUID") {
        out.push_str("from uuid import UUID as _dw_UUID\n");
    }
    out.push('\n');

    let mut root_items = Vec::new();
    if full_probe.contains("_DynWinRTValue") {
        root_items.push("DynWinRTValue as _DynWinRTValue");
    }
    if full_probe.contains("_WinGUID") {
        root_items.push("WinGUID as _WinGUID");
    }
    if !root_items.is_empty() {
        out.push_str(&format!("from dynwinrt import {}\n", root_items.join(", ")));
    }
    if full_probe.contains("_DynComValue") {
        out.push_str("from dynwinrt.com.abi import DynComValue as _DynComValue\n");
    }

    let mut win32_imports = Vec::new();
    for (needle, spec) in [
        (
            "_DynWin32NativeStruct",
            "DynWin32NativeStruct as _DynWin32NativeStruct",
        ),
        ("_DynWin32Resource", "DynWin32Resource as _DynWin32Resource"),
        (
            "_DynWin32SubsystemContext",
            "DynWin32SubsystemContext as _DynWin32SubsystemContext",
        ),
    ] {
        if full_probe.contains(needle) {
            win32_imports.push(spec.to_string());
        }
    }
    for handle in &shared_handles {
        win32_imports.push(format!("{handle} as {handle}"));
    }
    if !win32_imports.is_empty() {
        out.push_str(&format!(
            "from dynwinrt.win32 import (\n    {},\n)\n\n",
            win32_imports.join(",\n    ")
        ));
    }

    out.push_str(&aliases);
    out.push_str(&body);
    out
}

fn handle_brand_union(name: &str, declared_handles: &BTreeSet<String>) -> Option<String> {
    if let Some(family) = handle_input_family(name) {
        let valid: Vec<&str> = family
            .iter()
            .copied()
            .filter(|h| declared_handles.contains(*h))
            .collect();
        if !valid.is_empty() {
            return Some(valid.join(" | "));
        }
    }
    declared_handles.contains(name).then(|| name.to_string())
}

fn handle_input_pyi(name: &str, declared_handles: &BTreeSet<String>) -> String {
    match handle_brand_union(name, declared_handles) {
        Some(union) => format!("{union} | _DynWin32Resource[{union}]"),
        None => "int | _DynWin32Resource[_dw_Any]".into(),
    }
}

fn handle_resource_pyi(name: &str, declared_handles: &BTreeSet<String>) -> String {
    match handle_brand_union(name, declared_handles) {
        Some(union) => format!("_DynWin32Resource[{union}]"),
        None => "_DynWin32Resource[_dw_Any]".into(),
    }
}

fn exact_handle_pyi(name: &str, declared_handles: &BTreeSet<String>) -> String {
    if declared_handles.contains(name) {
        name.to_string()
    } else {
        "int".into()
    }
}

fn render_enum_pyi(out: &mut String, definition: &EnumDefinition) {
    if definition.is_flags {
        out.push_str(&format!(
            "class {}(_dw_IntFlag, boundary=_dw_KEEP):\n",
            definition.name
        ));
    } else {
        out.push_str(&format!("class {}(_dw_IntEnum):\n", definition.name));
    }
    if definition.members.is_empty() {
        out.push_str("    pass\n\n");
        return;
    }
    let mut used = BTreeSet::new();
    for member in &definition.members {
        let mut name = py_enum_member_name(&member.name);
        while !used.insert(name.clone()) {
            name.push('_');
        }
        out.push_str(&format!("    {name} = {}\n", member.value));
    }
    out.push('\n');
}

fn render_constant_pyi(constant: &PyConstant, declared_handles: &BTreeSet<String>) -> String {
    let typ = match &constant.value {
        PyConstantValue::Bool(_) => "bool".to_string(),
        PyConstantValue::Int(_) => "int".to_string(),
        PyConstantValue::Float32Bits(_) | PyConstantValue::Float64Bits(_) => "float".to_string(),
        PyConstantValue::String(_) => "str".to_string(),
        PyConstantValue::BrandedHandle { handle_name, .. } => {
            exact_handle_pyi(handle_name, declared_handles)
        }
    };
    format!("{}: _dw_Final[{typ}]\n", constant.name)
}

fn pod_scalar_pyi(scalar: NativeScalar) -> &'static str {
    match scalar {
        NativeScalar::F32 | NativeScalar::F64 => "float",
        NativeScalar::I8
        | NativeScalar::U8
        | NativeScalar::I16
        | NativeScalar::U16
        | NativeScalar::I32
        | NativeScalar::U32
        | NativeScalar::I64
        | NativeScalar::U64
        | NativeScalar::NativeIsize
        | NativeScalar::NativeUsize => "int",
    }
}

fn pod_field_single_pyi(
    field: &PyPodField,
    declared_handles: &BTreeSet<String>,
) -> (String, String) {
    match &field.semantics {
        PodFieldSemantics::Bool8 | PodFieldSemantics::Bool32 => ("bool".into(), "bool".into()),
        PodFieldSemantics::Char16 => ("int".into(), "_dw_SupportsIndex".into()),
        PodFieldSemantics::Guid => ("_WinGUID".into(), "_GuidLike".into()),
        PodFieldSemantics::Handle { name } => (
            exact_handle_pyi(name, declared_handles),
            handle_input_pyi(name, declared_handles),
        ),
        PodFieldSemantics::Enum { name, .. } => {
            (name.clone(), format!("{name} | _dw_SupportsIndex"))
        }
        PodFieldSemantics::NestedStruct { symbol } => {
            let sym = if matches!(symbol.as_str(), "SIZE" | "ALIGNMENT" | "DESCRIPTOR") {
                format!("_TYPE_{symbol}")
            } else {
                symbol.clone()
            };
            (sym.clone(), sym)
        }
        PodFieldSemantics::AnonymousNestedAggregate => (
            "_DynWin32NativeStruct[_dw_Any]".into(),
            "_DynWin32NativeStruct[_dw_Any]".into(),
        ),
        PodFieldSemantics::Scalar => match &field.typ {
            NativeFieldType::Scalar(scalar) => {
                let read = pod_scalar_pyi(*scalar);
                let write = if read == "int" {
                    "_dw_SupportsIndex"
                } else {
                    "float"
                };
                (read.into(), write.into())
            }
            NativeFieldType::Guid => ("_WinGUID".into(), "_GuidLike".into()),
            NativeFieldType::Handle { .. } => (
                "int".into(),
                "_dw_SupportsIndex | _DynWin32Resource[_dw_Any]".into(),
            ),
            NativeFieldType::Struct { .. } | NativeFieldType::Union { .. } => (
                "_DynWin32NativeStruct[_dw_Any]".into(),
                "_DynWin32NativeStruct[_dw_Any]".into(),
            ),
            NativeFieldType::Pointer { .. } => {
                unreachable!("pointer field excluded from POD fields")
            }
        },
    }
}

fn render_pod_struct_pyi(
    out: &mut String,
    symbol: &str,
    pod: &PyPodStruct,
    declared_handles: &BTreeSet<String>,
) {
    if pod.emit_size_const {
        out.push_str(&format!("{symbol}_SIZE: _dw_Final[int]\n"));
    }
    if pod.emit_alignment_const {
        out.push_str(&format!("{symbol}_ALIGNMENT: _dw_Final[int]\n"));
    }

    let mut init_params = Vec::new();
    let mut props = String::new();

    for field in &pod.fields {
        let prop = &field.py_name;
        let (elem_read, elem_write) = pod_field_single_pyi(field, declared_handles);
        if field.readonly {
            props.push_str(&format!(
                "    @property\n    def {prop}(self) -> {elem_read}: ...\n"
            ));
            continue;
        }
        if field.count == 1 {
            init_params.push(format!("{prop}: {elem_write} = ..."));
            props.push_str(&format!(
                "    @property\n    def {prop}(self) -> {elem_read}: ...\n\
                 \x20   @{prop}.setter\n    def {prop}(self, value: {elem_write}) -> None: ...\n"
            ));
        } else {
            let is_u8_array = matches!(field.typ, NativeFieldType::Scalar(NativeScalar::U8));
            let read_arr = format!("tuple[{elem_read}, ...]");
            let write_arr = if is_u8_array {
                format!("_dw_Sequence[{elem_write}] | _Buffer")
            } else {
                format!("_dw_Sequence[{elem_write}]")
            };
            init_params.push(format!("{prop}: {write_arr} = ..."));
            props.push_str(&format!(
                "    @property\n    def {prop}(self) -> {read_arr}: ...\n\
                 \x20   @{prop}.setter\n    def {prop}(self, value: {write_arr}) -> None: ...\n"
            ));
            if let Some(text_prop) = &field.text_py_name {
                init_params.push(format!("{text_prop}: str = ..."));
                props.push_str(&format!(
                    "    @property\n    def {text_prop}(self) -> str: ...\n\
                     \x20   @{text_prop}.setter\n    def {text_prop}(self, value: str) -> None: ...\n"
                ));
            }
        }
    }

    out.push_str(&format!(
        "@_dw_final\nclass {symbol}:\n\
         \x20   __slots__ = (\"_struct\",)\n\
         \x20   SIZE: _dw_Final[int]\n\
         \x20   ALIGNMENT: _dw_Final[int]\n\
         \x20   DESCRIPTOR: _dw_Final[str]\n"
    ));
    if init_params.is_empty() {
        out.push_str("    def __init__(self) -> None: ...\n");
    } else {
        out.push_str(&format!(
            "    def __init__(self, *, {}) -> None: ...\n",
            init_params.join(", ")
        ));
    }
    out.push_str(&format!(
        "    @classmethod\n\
         \x20   def zeroed(cls) -> _dw_Self: ...\n\
         \x20   @classmethod\n\
         \x20   def from_bytes(cls, data: _Buffer) -> _dw_Self: ...\n\
         \x20   @classmethod\n\
         \x20   def from_native(cls, native: _DynWin32NativeStruct[_dw_Any]) -> _dw_Self: ...\n\
         \x20   @classmethod\n\
         \x20   def _from_native(cls, native: _DynWin32NativeStruct[_dw_Any]) -> _dw_Self: ...\n\
         \x20   @property\n\
         \x20   def native(self) -> _DynWin32NativeStruct[_dw_Any]: ...\n\
         \x20   @property\n\
         \x20   def native_struct(self) -> _DynWin32NativeStruct[_dw_Any]: ...\n\
         \x20   @property\n\
         \x20   def byte_size(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def alignment(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def descriptor(self) -> str: ...\n\
         {props}\
         \x20   def read_utf16_field(self, field: str | _dw_SupportsIndex) -> str: ...\n\
         \x20   def write_utf16_field(self, field: str | _dw_SupportsIndex, text: str) -> None: ...\n\
         \x20   def read_ansi_field(self, field: str | _dw_SupportsIndex) -> str: ...\n\
         \x20   def write_ansi_field(self, field: str | _dw_SupportsIndex, text: str) -> None: ...\n\
         \x20   def to_bytes(self) -> bytes: ...\n\
         \x20   def clone(self) -> _dw_Self: ...\n\
         \x20   def __len__(self) -> int: ...\n\
         \x20   def __enter__(self) -> _dw_Self: ...\n\
         \x20   def __exit__(\n\
         \x20       self,\n\
         \x20       exc_type: type[BaseException] | None,\n\
         \x20       exc_value: BaseException | None,\n\
         \x20       traceback: _dw_TracebackType | None,\n\
         \x20   ) -> bool: ...\n\
         \x20   if sys.version_info >= (3, 12):\n\
         \x20       def __buffer__(self, flags: int, /) -> memoryview: ...\n\
         \x20       def __release_buffer__(self, buffer: memoryview, /) -> None: ...\n\n"
    ));

    if matches!(symbol, "SIZE" | "ALIGNMENT" | "DESCRIPTOR") {
        out.push_str(&format!("_TYPE_{symbol}: _dw_TypeAlias = {symbol}\n\n"));
    }

    if init_params.is_empty() {
        out.push_str(&format!(
            "def {}(data: _Buffer | None = ...) -> {symbol}: ...\n\n",
            pod.factory_name
        ));
    } else {
        out.push_str(&format!(
            "@_dw_overload\ndef {}(data: _Buffer | None = None) -> {symbol}: ...\n\
             @_dw_overload\ndef {}(*, {}) -> {symbol}: ...\n\n",
            pod.factory_name,
            pod.factory_name,
            init_params.join(", ")
        ));
    }
}

fn render_native_builder_pyi(
    out: &mut String,
    symbol: &str,
    layout: &NativeLayout,
    builder: &PyNativeBuilder,
    declared_handles: &BTreeSet<String>,
) {
    if builder.emit_size_const {
        out.push_str(&format!("{symbol}_SIZE: _dw_Final[int]\n"));
    }
    if builder.emit_alignment_const {
        out.push_str(&format!("{symbol}_ALIGNMENT: _dw_Final[int]\n"));
    }
    out.push_str(&format!(
        "{symbol}: _dw_TypeAlias = _DynWin32NativeStruct[_dw_Literal[\"{}.{}\"]]\n",
        layout.namespace, layout.name
    ));
    let mut params = Vec::new();
    for field in &builder.fields {
        let typ = match &field.kind {
            NativeBuilderFieldKind::InlineUtf16 => "str | None".to_string(),
            NativeBuilderFieldKind::Guid => "_GuidLike | None".to_string(),
            NativeBuilderFieldKind::Boolean => "bool".to_string(),
            NativeBuilderFieldKind::U16 { enum_name }
            | NativeBuilderFieldKind::I32 { enum_name }
            | NativeBuilderFieldKind::U32 { enum_name, .. } => {
                let numeric = if field.optional { "int | None" } else { "int" };
                match enum_name {
                    Some(name) => format!("{name} | {numeric}"),
                    None => numeric.to_string(),
                }
            }
            NativeBuilderFieldKind::DataPointer { nullable: true } => "_Buffer | None".to_string(),
            NativeBuilderFieldKind::DataPointer { nullable: false } => {
                if field.optional {
                    "_Buffer | None".to_string()
                } else {
                    "_Buffer".to_string()
                }
            }
            NativeBuilderFieldKind::CountedBuffer { nullable: true, .. } => {
                "_ImmutableBuffer | None".to_string()
            }
            NativeBuilderFieldKind::CountedBuffer {
                nullable: false, ..
            } => {
                if field.optional {
                    "_ImmutableBuffer | None".to_string()
                } else {
                    "_ImmutableBuffer".to_string()
                }
            }
            NativeBuilderFieldKind::String { nullable: true, .. } => {
                "str | _Buffer | None".to_string()
            }
            NativeBuilderFieldKind::String {
                nullable: false, ..
            } => {
                if field.optional {
                    "str | _Buffer | None".to_string()
                } else {
                    "str | _Buffer".to_string()
                }
            }
            NativeBuilderFieldKind::BorrowedHandle {
                handle_name,
                nullable,
                ..
            } => {
                let base = match handle_name {
                    Some(name) => handle_input_pyi(name, declared_handles),
                    None => "int | _DynWin32Resource[_dw_Any]".to_string(),
                };
                if *nullable || field.optional {
                    format!("{base} | None")
                } else {
                    base
                }
            }
        };
        let default = if field.optional { " = ..." } else { "" };
        params.push(format!("{}: {typ}{default}", field.py_name));
    }
    if params.is_empty() {
        out.push_str(&format!(
            "def {}() -> {symbol}: ...\n",
            builder.factory_name
        ));
    } else {
        out.push_str(&format!(
            "def {}(*, {}) -> {symbol}: ...\n",
            builder.factory_name,
            params.join(", ")
        ));
    }
    for field in &builder.outputs {
        let ret = match &field.kind {
            NativeOutputFieldKind::U32 => "int".to_string(),
            NativeOutputFieldKind::Resource {
                handle_name: Some(name),
                ..
            } => {
                let brand = exact_handle_pyi(name, declared_handles);
                format!("_DynWin32Resource[{brand}] | None")
            }
            NativeOutputFieldKind::Resource {
                handle_name: None, ..
            } => "_DynWin32Resource[_dw_Any] | None".to_string(),
            NativeOutputFieldKind::OwnedBytes { .. } => "bytes | None".to_string(),
        };
        out.push_str(&format!(
            "def {}(value: {symbol}) -> {ret}: ...\n",
            field.extractor_name
        ));
    }
    out.push('\n');
}

fn render_opaque_layout_pyi(out: &mut String, layout: &NativeLayout, opaque: &PyOpaqueLayout) {
    let symbol = &opaque.symbol;
    out.push_str(&format!(
        "{symbol}: _dw_TypeAlias = _DynWin32NativeStruct[_dw_Literal[\"{}.{}\"]]\n",
        layout.namespace, layout.name
    ));
    if opaque.contains_pointers {
        out.push_str(&format!(
            "def {}() -> {symbol}: ...\n\n",
            opaque.factory_name
        ));
    } else {
        out.push_str(&format!(
            "def {}(data: _Buffer | None = ...) -> {symbol}: ...\n\n",
            opaque.factory_name
        ));
    }
}

fn render_function_pyi(
    out: &mut String,
    function: &PyFunction,
    symbols: &BTreeMap<(String, String), String>,
    declared_handles: &BTreeSet<String>,
) {
    let mut params = function
        .parameters
        .iter()
        .enumerate()
        .map(|(parameter_index, parameter)| {
            let mut typ = pyi_parameter_type(
                function,
                parameter_index,
                &parameter.typ,
                symbols,
                declared_handles,
            );
            if parameter.nullable {
                typ.push_str(" | None");
            }
            format!("{}: {typ}", parameter.name)
        })
        .collect::<Vec<_>>();
    if function.subsystem.is_some() {
        params.insert(0, "subsystem: _DynWin32SubsystemContext".into());
    }
    let return_layout_symbol = function
        .runtime
        .return_aggregate
        .as_ref()
        .and_then(|layout| symbols.get(&(layout.namespace.clone(), layout.name.clone())))
        .map(String::as_str);
    let ret = match &function.return_shape {
        PyReturnShape::Void => "None".to_string(),
        PyReturnShape::Direct {
            typ,
            may_be_unavailable,
            ..
        } => pyi_result_type(
            typ,
            *may_be_unavailable,
            return_layout_symbol,
            declared_handles,
        ),
        PyReturnShape::Structured { class_name, .. } => class_name.clone(),
    };
    out.push_str(&format!(
        "def {}({}) -> {ret}: ...\n",
        function.py_name,
        params.join(", ")
    ));
    if let Some(alias) = &function.unicode_alias {
        out.push_str(&format!("{alias} = {}\n", function.py_name));
    }
}

fn pyi_parameter_type(
    function: &PyFunction,
    parameter_index: usize,
    typ: &PySurfaceType,
    symbols: &BTreeMap<(String, String), String>,
    declared_handles: &BTreeSet<String>,
) -> String {
    match typ {
        PySurfaceType::Bool => "bool".into(),
        PySurfaceType::Int => "int".into(),
        PySurfaceType::Float => "float".into(),
        PySurfaceType::Enum(name) => format!("{name} | _dw_SupportsIndex"),
        PySurfaceType::Handle(name) => handle_input_pyi(name, declared_handles),
        PySurfaceType::RawHandle(name) => exact_handle_pyi(name, declared_handles),
        PySurfaceType::Buffer { writable: true } => "_WritableBuffer".into(),
        PySurfaceType::Buffer { writable: false } => "_Buffer".into(),
        PySurfaceType::String(_) => "str | _Buffer".into(),
        PySurfaceType::MultiString(_) => "str | _dw_Sequence[str] | _Buffer".into(),
        PySurfaceType::ManagedResource(Some(name)) => handle_resource_pyi(name, declared_handles),
        PySurfaceType::ManagedResource(None) => "_DynWin32Resource[_dw_Any]".into(),
        PySurfaceType::NativeStruct(name) | PySurfaceType::NativeUnion(name) => {
            if let Some(layout) = function.inputs.iter().find_map(|input| match input {
                PyInputExpression::NativeAggregate {
                    parameter_index: index,
                    layout,
                    ..
                } if *index == parameter_index => Some(layout),
                _ => None,
            }) && let Some(symbol) =
                symbols.get(&(layout.namespace.clone(), layout.name.clone()))
            {
                symbol.clone()
            } else {
                name.clone()
            }
        }
        PySurfaceType::ComInterface(_) => "_ComInput".into(),
        PySurfaceType::OwnedString { .. }
        | PySurfaceType::Resource(_)
        | PySurfaceType::ResourceOrHandle(_) => unreachable!("output-only surface type"),
    }
}

fn pyi_result_type(
    typ: &PySurfaceType,
    may_be_unavailable: bool,
    layout_symbol: Option<&str>,
    declared_handles: &BTreeSet<String>,
) -> String {
    let mut base = match typ {
        PySurfaceType::Bool => "bool".into(),
        PySurfaceType::Int => "int".into(),
        PySurfaceType::Float => "float".into(),
        PySurfaceType::Enum(name) => name.clone(),
        PySurfaceType::Handle(name) | PySurfaceType::RawHandle(name) => {
            exact_handle_pyi(name, declared_handles)
        }
        PySurfaceType::Buffer { writable: true } => "_WritableBuffer".into(),
        PySurfaceType::Buffer { writable: false } => "_Buffer".into(),
        PySurfaceType::String(_) => "str".into(),
        PySurfaceType::MultiString(_) => "str".into(),
        PySurfaceType::OwnedString { nullable: true } => "str | None".into(),
        PySurfaceType::OwnedString { nullable: false } => "str".into(),
        PySurfaceType::ManagedResource(Some(name)) => handle_resource_pyi(name, declared_handles),
        PySurfaceType::ManagedResource(None) => "_DynWin32Resource[_dw_Any]".into(),
        PySurfaceType::Resource(Some(name)) => {
            let brand = exact_handle_pyi(name, declared_handles);
            format!("_DynWin32Resource[{brand}] | None")
        }
        PySurfaceType::Resource(None) => "_DynWin32Resource[_dw_Any] | None".into(),
        PySurfaceType::ResourceOrHandle(Some(name)) => {
            let brand = exact_handle_pyi(name, declared_handles);
            format!("_DynWin32Resource[{brand}] | {brand} | None")
        }
        PySurfaceType::ResourceOrHandle(None) => "_DynWin32Resource[_dw_Any] | int | None".into(),
        PySurfaceType::NativeStruct(name) | PySurfaceType::NativeUnion(name) => layout_symbol
            .map(str::to_owned)
            .unwrap_or_else(|| name.clone()),
        PySurfaceType::ComInterface(_) => "_DynComValue".into(),
    };
    if may_be_unavailable
        && !matches!(
            typ,
            PySurfaceType::Resource(_)
                | PySurfaceType::ResourceOrHandle(_)
                | PySurfaceType::OwnedString { nullable: true }
        )
    {
        base.push_str(" | None");
    }
    base
}
