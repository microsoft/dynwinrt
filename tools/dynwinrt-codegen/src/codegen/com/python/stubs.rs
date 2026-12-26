// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Pure `.pyi` stub rendering for validated Classic-COM IR.
//!
//! Produces strict `mypy --strict` and `pyright` (strict mode) compatible
//! declarations for interfaces, coclasses, enums, native POD structs, and
//! native POD unions.

use std::collections::{BTreeMap, BTreeSet};

use super::super::ir::{
    ActivationPlan, ComSinkReturnConvention, ComType, CopyArguments, CopyResult,
    NativePodFieldSemantics, NativePodFieldType, NativePodLayout, NativePodScalar,
    NativeUnionFieldType, NativeUnionLayout, PointerAliasKind, ProjectedComEnum,
    ProjectedComMethod, ProjectedComMethodKind, ProjectedEnumValue, ResultConversion, ResultSource,
    StringEncoding, is_known_branded_handle_name,
};
use super::layout::{com_runtime_relative_import, relative_module_import};
use super::naming::{py_enum_member_name, py_unique_param_names, to_snake_case};
use super::overloads::{
    PyDispatchShape, PyOverloadDispatch, PyProjectedCoclass, PyProjectedInterface,
    PyProjectedMethod, PyProjectedNativeCompletion, PyProjectedSinkMethod,
};
use super::render::{
    GENERATED_HEADER, collect_enumerator_interfaces, collect_pointer_aliases,
    collect_scalar_aliases, input_params, py_pod_field_name, sort_overload_branches,
    surface_param_names,
};
use super::types::{
    callback_output_type_pyi, callback_param_type_pyi, handle_input_symbols_pyi,
    handle_input_type_pyi, method_result_type_pyi, native_pod_layout_py, native_union_layout_py,
    param_input_type_pyi, py_string_literal, result_type_pyi, scalar_type_pyi,
};

pub(super) fn render_native_completion_pyi(plan: &PyProjectedNativeCompletion) -> String {
    let function_name = plan.function_name.as_str();
    format!(
        "{GENERATED_HEADER}from __future__ import annotations\n\n\
         import asyncio\n\
         from typing import TypeVar\n\n\
         _T = TypeVar(\"_T\")\n\n\
         __all__ = [{name_lit}]\n\n\
         def {function_name}(\n\
         {i4}device_interface_path: str,\n\
         {i4}interface_class: type[_T],\n\
         ) -> asyncio.Future[_T]: ...\n",
        name_lit = py_string_literal(function_name),
        i4 = "    ",
    )
}

pub(super) fn render_coclass_pyi(meta: &PyProjectedCoclass) -> String {
    let primary = &meta.primary_interface;
    let primary_import = relative_module_import(&meta.namespace, &primary.namespace, &primary.name);
    let mut out = String::new();
    out.push_str(GENERATED_HEADER);
    out.push_str("from __future__ import annotations\n\n");
    out.push_str("from typing import ClassVar, Final, SupportsIndex, TypeVar\n\n");
    out.push_str("from dynwinrt import WinGUID\n");
    out.push_str("from dynwinrt.com import CLSCTX_INPROC_SERVER\n");
    out.push_str(&format!(
        "from {primary_import} import {0} as {0}\n\n",
        primary.name
    ));
    out.push_str("_T = TypeVar(\"_T\")\n\n");
    out.push_str(&format!("CLSID_{}: Final[WinGUID]\n\n", meta.name));
    out.push_str(&format!(
        "__all__ = [\"CLSID_{0}\", \"{0}\"]\n\n",
        meta.name
    ));
    out.push_str(&format!("class {}({}):\n", meta.name, primary.name));
    out.push_str("    CLSID: ClassVar[WinGUID]\n");
    out.push_str(
        "    def __init__(self, clsctx: SupportsIndex = CLSCTX_INPROC_SERVER) -> None: ...\n",
    );
    out.push_str("    def as_interface(self, interface_cls: type[_T]) -> _T: ...\n");
    out.push_str("    def try_as(self, interface_cls: type[_T]) -> _T | None: ...\n");
    out.push_str("    def supports(self, interface_cls: type[object]) -> bool: ...\n");
    out
}

pub(super) fn render_enum_pyi(en: &ProjectedComEnum, is_flags: bool) -> String {
    let mut out = String::new();
    out.push_str(GENERATED_HEADER);
    out.push_str("from __future__ import annotations\n\n");
    if is_flags {
        out.push_str("from enum import KEEP, IntFlag\n\n");
    } else {
        out.push_str("from enum import IntEnum\n\n");
    }
    out.push_str(&format!("__all__ = [\"{}\"]\n\n", en.name));
    if is_flags {
        out.push_str(&format!("class {}(IntFlag, boundary=KEEP):\n", en.name));
    } else {
        out.push_str(&format!("class {}(IntEnum):\n", en.name));
    }
    if en.members.is_empty() {
        out.push_str("    ...\n");
    } else {
        for member in &en.members {
            let member_name = py_enum_member_name(&member.name);
            let value = match member.value {
                ProjectedEnumValue::Signed(v) => v.to_string(),
                ProjectedEnumValue::Unsigned(v) => v.to_string(),
            };
            out.push_str(&format!("    {member_name} = {value}\n"));
        }
    }
    out
}

fn py_pod_scalar_types(scalar: NativePodScalar) -> (&'static str, &'static str) {
    match scalar {
        NativePodScalar::F32 | NativePodScalar::F64 => ("float", "float"),
        NativePodScalar::I8
        | NativePodScalar::U8
        | NativePodScalar::I16
        | NativePodScalar::U16
        | NativePodScalar::I32
        | NativePodScalar::U32
        | NativePodScalar::I64
        | NativePodScalar::U64
        | NativePodScalar::NativeIsize
        | NativePodScalar::NativeUsize => ("int", "SupportsIndex"),
    }
}

fn py_pod_single_field_types(
    typ: &NativePodFieldType,
    semantics: &NativePodFieldSemantics,
    handle_imports: &mut BTreeSet<String>,
    nested_imports: &mut BTreeMap<(String, String), String>,
    enum_imports: &mut BTreeMap<(String, String), String>,
    needs_guid: &mut bool,
) -> (String, String) {
    match semantics {
        NativePodFieldSemantics::Bool | NativePodFieldSemantics::Win32Bool => {
            ("bool".into(), "bool".into())
        }
        NativePodFieldSemantics::Char16 => ("str".into(), "str".into()),
        NativePodFieldSemantics::Guid => {
            *needs_guid = true;
            ("WinGUID".into(), "_GuidLike".into())
        }
        NativePodFieldSemantics::Pointer => ("int".into(), "SupportsIndex".into()),
        NativePodFieldSemantics::Handle { name, .. } => {
            if is_known_branded_handle_name(name) {
                handle_imports.insert(name.clone());
                for extra in handle_input_symbols_pyi(name) {
                    handle_imports.insert((*extra).to_string());
                }
                (name.clone(), handle_input_type_pyi(name))
            } else {
                ("int".into(), "SupportsIndex".into())
            }
        }
        NativePodFieldSemantics::Enum {
            namespace, name, ..
        } => {
            enum_imports.insert((namespace.clone(), name.clone()), name.clone());
            (name.clone(), format!("{name} | SupportsIndex"))
        }
        NativePodFieldSemantics::NestedStruct { namespace, name } => {
            nested_imports.insert((namespace.clone(), name.clone()), name.clone());
            (name.clone(), name.clone())
        }
        NativePodFieldSemantics::AnonymousNestedStruct => {
            ("DynComNativeStruct".into(), "DynComNativeStruct".into())
        }
        NativePodFieldSemantics::Scalar => match typ {
            NativePodFieldType::Scalar(scalar) => {
                let (r, w) = py_pod_scalar_types(*scalar);
                (r.into(), w.into())
            }
            NativePodFieldType::Guid => {
                *needs_guid = true;
                ("WinGUID".into(), "_GuidLike".into())
            }
            NativePodFieldType::Pointer => ("int".into(), "SupportsIndex".into()),
            NativePodFieldType::Struct { .. } => {
                ("DynComNativeStruct".into(), "DynComNativeStruct".into())
            }
        },
    }
}

pub(super) fn render_native_pod_pyi(layout: &NativePodLayout) -> String {
    let layout_var = native_pod_layout_py(layout);
    let snake = to_snake_case(&layout.name);
    let name = &layout.name;

    let mut used = BTreeSet::new();
    let mut handle_imports = BTreeSet::new();
    let mut nested_imports = BTreeMap::<(String, String), String>::new();
    let mut enum_imports = BTreeMap::<(String, String), String>::new();
    let mut needs_guid = false;

    let mut init_params = Vec::new();
    let mut props_pyi = String::new();

    for field in &layout.x64.fields {
        let prop = py_pod_field_name(&field.name, &mut used);
        let readonly = layout.is_size_of_layout_field(&field.name);
        if readonly {
            props_pyi.push_str(&format!(
                "    @property\n    def {prop}(self) -> int: ...\n"
            ));
            continue;
        }
        let (elem_read, elem_write) = py_pod_single_field_types(
            &field.typ,
            &field.semantics,
            &mut handle_imports,
            &mut nested_imports,
            &mut enum_imports,
            &mut needs_guid,
        );
        if field.count == 1 {
            init_params.push(format!("{prop}: {elem_write} = ..."));
            props_pyi.push_str(&format!(
                "    @property\n    def {prop}(self) -> {elem_read}: ...\n    @{prop}.setter\n    def {prop}(self, value: {elem_write}) -> None: ...\n"
            ));
        } else {
            let is_u8_array = matches!(field.typ, NativePodFieldType::Scalar(NativePodScalar::U8));
            let is_char16_array = matches!(field.semantics, NativePodFieldSemantics::Char16);
            let (arr_read, arr_write) = if is_u8_array {
                (
                    "bytes".to_string(),
                    "bytes | bytearray | memoryview | Sequence[SupportsIndex]".to_string(),
                )
            } else if is_char16_array {
                (
                    "tuple[int, ...]".to_string(),
                    "Sequence[SupportsIndex]".to_string(),
                )
            } else {
                (
                    format!("tuple[{elem_read}, ...]"),
                    format!("Sequence[{elem_write}]"),
                )
            };
            init_params.push(format!("{prop}: {arr_write} = ..."));
            props_pyi.push_str(&format!(
                "    @property\n    def {prop}(self) -> {arr_read}: ...\n    @{prop}.setter\n    def {prop}(self, value: {arr_write}) -> None: ...\n"
            ));
            if is_char16_array {
                let text_prop = py_pod_field_name(&format!("{prop}_text"), &mut used);
                init_params.push(format!("{text_prop}: str = ..."));
                props_pyi.push_str(&format!(
                    "    @property\n    def {text_prop}(self) -> str: ...\n    @{text_prop}.setter\n    def {text_prop}(self, value: str) -> None: ...\n"
                ));
            }
        }
    }

    let mut out = String::new();
    out.push_str(GENERATED_HEADER);
    out.push_str("from __future__ import annotations\n\n");
    out.push_str("import sys\n");
    out.push_str("from collections.abc import Iterator as _DynWinRtIterator, Sequence as _DynWinRtSequence\n");
    out.push_str("from types import TracebackType as _DynWinRtTracebackType\n");
    out.push_str("from typing import Any as _DynWinRtAny, Final as _DynWinRtFinal, Literal as _DynWinRtLiteral, SupportsIndex as _DynWinRtSupportsIndex, TypeAlias as _DynWinRtTypeAlias, final as _dynwinrt_final, overload as _dynwinrt_overload\n");
    if needs_guid {
        out.push_str("from uuid import UUID as _DynWinRtUUID\n");
    }
    out.push('\n');
    if needs_guid {
        out.push_str("from dynwinrt import WinGUID as _DynWinRtWinGUID\n");
    }
    let mut com_imports = BTreeSet::from([
        "DynComNativeStruct as _DynComNativeStruct".to_string(),
        "DynComNativeStructArray as _DynComNativeStructArray".to_string(),
    ]);
    for handle in handle_imports {
        com_imports.insert(format!("{handle} as {handle}"));
    }
    out.push_str(&format!(
        "from dynwinrt.com import {}\n",
        com_imports.into_iter().collect::<Vec<_>>().join(", ")
    ));
    for ((en_ns, en_name), local) in &enum_imports {
        let rel = relative_module_import(&layout.namespace, en_ns, en_name);
        out.push_str(&format!("from {rel} import {local} as {local}\n"));
    }
    for ((n_ns, n_name), local) in &nested_imports {
        let rel = relative_module_import(&layout.namespace, n_ns, n_name);
        out.push_str(&format!("from {rel} import {local} as {local}\n"));
    }
    out.push('\n');
    out.push_str("if sys.version_info >= (3, 12):\n");
    out.push_str("    from collections.abc import Buffer as _Buffer\n");
    out.push_str("else:\n");
    out.push_str("    _Buffer: _DynWinRtTypeAlias = _DynWinRtAny\n\n");
    if needs_guid {
        out.push_str("_GuidLike: _DynWinRtTypeAlias = _DynWinRtWinGUID | _DynWinRtUUID | str\n\n");
    }
    out.push_str(&format!("{layout_var}: _DynWinRtFinal[str]\n\n"));
    out.push_str(&format!(
        "__all__ = [\"{name}\", \"{name}Array\", \"create_{snake}\", \"create_{snake}_array\"]\n\n"
    ));

    let alias_types = |s: &str| {
        s.replace("SupportsIndex", "_DynWinRtSupportsIndex")
            .replace("Sequence[", "_DynWinRtSequence[")
            .replace("WinGUID", "_DynWinRtWinGUID")
            .replace("DynComNativeStruct", "_DynComNativeStruct")
    };
    let aliased_init_params: Vec<String> = init_params.iter().map(|p| alias_types(p)).collect();
    let aliased_props_pyi = alias_types(&props_pyi);

    out.push_str(&format!("@_dynwinrt_final\nclass {name}:\n"));
    out.push_str("    __slots__ = (\"_struct\",)\n");
    if aliased_init_params.is_empty() {
        out.push_str("    def __init__(self) -> None: ...\n");
    } else {
        out.push_str(&format!(
            "    def __init__(self, *, {}) -> None: ...\n",
            aliased_init_params.join(", ")
        ));
    }
    out.push_str(&format!(
        "    @classmethod\n\
         \x20   def zeroed(cls) -> {name}: ...\n\
         \x20   @classmethod\n\
         \x20   def from_bytes(cls, data: _Buffer) -> {name}: ...\n\
         \x20   @classmethod\n\
         \x20   def from_native(cls, native: _DynComNativeStruct) -> {name}: ...\n\
         \x20   @classmethod\n\
         \x20   def _from_native(cls, native: _DynComNativeStruct) -> {name}: ...\n\
         \x20   @property\n\
         \x20   def native_struct(self) -> _DynComNativeStruct: ...\n\
         \x20   @property\n\
         \x20   def name(self) -> str: ...\n\
         \x20   @property\n\
         \x20   def byte_size(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def alignment(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def field_count(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def field_names(self) -> tuple[str, ...]: ...\n\
         \x20   @property\n\
         \x20   def descriptor(self) -> str: ...\n\
         \x20   @property\n\
         \x20   def is_released(self) -> bool: ...\n\
         {aliased_props_pyi}\
         \x20   def get_field(self, field: str | _DynWinRtSupportsIndex) -> _DynWinRtAny: ...\n\
         \x20   def set_field(self, field: str | _DynWinRtSupportsIndex, value: _DynWinRtAny) -> None: ...\n\
         \x20   def __getitem__(self, key: str | _DynWinRtSupportsIndex, /) -> _DynWinRtAny: ...\n\
         \x20   def __setitem__(self, key: str | _DynWinRtSupportsIndex, value: _DynWinRtAny, /) -> None: ...\n\
         \x20   def read_utf16_field(self, field: str | _DynWinRtSupportsIndex) -> str: ...\n\
         \x20   def write_utf16_field(self, field: str | _DynWinRtSupportsIndex, text: str) -> None: ...\n\
         \x20   def read_ansi_field(self, field: str | _DynWinRtSupportsIndex) -> str: ...\n\
         \x20   def write_ansi_field(self, field: str | _DynWinRtSupportsIndex, text: str) -> None: ...\n\
         \x20   def to_bytes(self) -> bytes: ...\n\
         \x20   def clone(self) -> {name}: ...\n\
         \x20   def copy(self) -> {name}: ...\n\
         \x20   def __copy__(self) -> {name}: ...\n\
         \x20   def release(self) -> None: ...\n\
         \x20   def __enter__(self) -> {name}: ...\n\
         \x20   def __exit__(\n\
         \x20       self,\n\
         \x20       exc_type: type[BaseException] | None,\n\
         \x20       exc_value: BaseException | None,\n\
         \x20       traceback: _DynWinRtTracebackType | None,\n\
         \x20   ) -> _DynWinRtLiteral[False]: ...\n\n"
    ));

    out.push_str(&format!(
        "@_dynwinrt_final\nclass {name}Array:\n\
         \x20   __slots__ = (\"_array\",)\n\
         \x20   def __init__(self, count: _DynWinRtSupportsIndex) -> None: ...\n\
         \x20   @classmethod\n\
         \x20   def zeroed(cls, count: _DynWinRtSupportsIndex) -> {name}Array: ...\n\
         \x20   @classmethod\n\
         \x20   def from_bytes(cls, data: _Buffer) -> {name}Array: ...\n\
         \x20   @classmethod\n\
         \x20   def from_structs(cls, items: _DynWinRtSequence[{name}]) -> {name}Array: ...\n\
         \x20   @classmethod\n\
         \x20   def from_native(cls, native: _DynComNativeStructArray) -> {name}Array: ...\n\
         \x20   @classmethod\n\
         \x20   def _from_native(cls, native: _DynComNativeStructArray) -> {name}Array: ...\n\
         \x20   @property\n\
         \x20   def native_array(self) -> _DynComNativeStructArray: ...\n\
         \x20   @property\n\
         \x20   def name(self) -> str: ...\n\
         \x20   @property\n\
         \x20   def element_size(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def alignment(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def byte_size(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def descriptor(self) -> str: ...\n\
         \x20   @property\n\
         \x20   def is_released(self) -> bool: ...\n\
         \x20   @property\n\
         \x20   def active_buffer_exports(self) -> int: ...\n\
         \x20   def __len__(self) -> int: ...\n\
         \x20   def get(self, index: _DynWinRtSupportsIndex) -> {name}: ...\n\
         \x20   def set(self, index: _DynWinRtSupportsIndex, value: {name}) -> None: ...\n\
         \x20   def __getitem__(self, key: _DynWinRtSupportsIndex, /) -> {name}: ...\n\
         \x20   def __setitem__(self, key: _DynWinRtSupportsIndex, value: {name}, /) -> None: ...\n\
         \x20   def __iter__(self) -> _DynWinRtIterator[{name}]: ...\n\
         \x20   def to_bytes(self) -> bytes: ...\n\
         \x20   def clone(self) -> {name}Array: ...\n\
         \x20   def copy(self) -> {name}Array: ...\n\
         \x20   def __copy__(self) -> {name}Array: ...\n\
         \x20   if sys.version_info >= (3, 12):\n\
         \x20       def __buffer__(self, flags: int, /) -> memoryview: ...\n\
         \x20       def __release_buffer__(self, buffer: memoryview, /) -> None: ...\n\
         \x20   def release(self) -> None: ...\n\
         \x20   def __enter__(self) -> {name}Array: ...\n\
         \x20   def __exit__(\n\
         \x20       self,\n\
         \x20       exc_type: type[BaseException] | None,\n\
         \x20       exc_value: BaseException | None,\n\
         \x20       traceback: _DynWinRtTracebackType | None,\n\
         \x20   ) -> _DynWinRtLiteral[False]: ...\n\n"
    ));

    if aliased_init_params.is_empty() {
        out.push_str(&format!(
            "def create_{snake}(data: _Buffer | None = ...) -> {name}: ...\n"
        ));
    } else {
        out.push_str(&format!(
            "@_dynwinrt_overload\n\
             def create_{snake}(data: _Buffer | None = None) -> {name}: ...\n\
             @_dynwinrt_overload\n\
             def create_{snake}(*, {}) -> {name}: ...\n",
            aliased_init_params.join(", ")
        ));
    }
    out.push_str("@_dynwinrt_overload\n");
    out.push_str(&format!(
        "def create_{snake}_array(count_or_data: _DynWinRtSupportsIndex) -> {name}Array: ...\n"
    ));
    out.push_str("@_dynwinrt_overload\n");
    out.push_str(&format!(
        "def create_{snake}_array(count_or_data: _Buffer) -> {name}Array: ...\n"
    ));
    out
}

fn union_field_type_as_pod_py(typ: &NativeUnionFieldType) -> NativePodFieldType {
    match typ {
        NativeUnionFieldType::Scalar(s) => NativePodFieldType::Scalar(*s),
        NativeUnionFieldType::Guid => NativePodFieldType::Guid,
        NativeUnionFieldType::Pointer => NativePodFieldType::Pointer,
        NativeUnionFieldType::Struct { name, layout } => NativePodFieldType::Struct {
            name: name.clone(),
            layout: layout.clone(),
        },
    }
}

pub(super) fn render_native_union_pyi(layout: &NativeUnionLayout) -> String {
    let layout_var = native_union_layout_py(layout);
    let snake = to_snake_case(&layout.name);
    let name = &layout.name;
    let fields = layout
        .x64
        .fields
        .iter()
        .map(|field| py_string_literal(&field.name))
        .collect::<Vec<_>>()
        .join(", ");

    let mut used = BTreeSet::new();
    let mut handle_imports = BTreeSet::new();
    let mut nested_imports = BTreeMap::<(String, String), String>::new();
    let mut enum_imports = BTreeMap::<(String, String), String>::new();
    let mut needs_guid = false;
    let mut needs_struct_import = false;
    let mut props_pyi = String::new();

    for field in &layout.x64.fields {
        let prop = py_pod_field_name(&field.name, &mut used);
        let pod_typ = union_field_type_as_pod_py(&field.typ);
        if matches!(
            field.semantics,
            NativePodFieldSemantics::AnonymousNestedStruct
        ) {
            needs_struct_import = true;
        }
        let (elem_read, elem_write) = py_pod_single_field_types(
            &pod_typ,
            &field.semantics,
            &mut handle_imports,
            &mut nested_imports,
            &mut enum_imports,
            &mut needs_guid,
        );
        if field.count == 1 {
            props_pyi.push_str(&format!(
                "    @property\n    def {prop}(self) -> {elem_read}: ...\n    @{prop}.setter\n    def {prop}(self, value: {elem_write}) -> None: ...\n"
            ));
        } else {
            let is_u8_array =
                matches!(field.typ, NativeUnionFieldType::Scalar(NativePodScalar::U8));
            let (arr_read, arr_write) = if is_u8_array {
                (
                    "bytes".to_string(),
                    "bytes | bytearray | memoryview | Sequence[SupportsIndex]".to_string(),
                )
            } else {
                (
                    format!("tuple[{elem_read}, ...]"),
                    format!("Sequence[{elem_write}]"),
                )
            };
            props_pyi.push_str(&format!(
                "    @property\n    def {prop}(self) -> {arr_read}: ...\n    @{prop}.setter\n    def {prop}(self, value: {arr_write}) -> None: ...\n"
            ));
        }
    }

    let mut out = String::new();
    out.push_str(GENERATED_HEADER);
    out.push_str("from __future__ import annotations\n\n");
    out.push_str("import sys\n");
    if props_pyi.contains("Sequence[") {
        out.push_str("from collections.abc import Sequence\n");
    }
    out.push_str("from types import TracebackType\n");
    let mut typing_imports = BTreeSet::from(["Any", "Final", "Literal", "TypeAlias", "final"]);
    if props_pyi.contains("SupportsIndex") {
        typing_imports.insert("SupportsIndex");
    }
    out.push_str(&format!(
        "from typing import {}\n",
        typing_imports.into_iter().collect::<Vec<_>>().join(", ")
    ));
    if needs_guid {
        out.push_str("from uuid import UUID\n");
    }
    out.push('\n');
    if needs_guid {
        out.push_str("from dynwinrt import WinGUID\n");
    }
    let mut com_imports = BTreeSet::from(["DynComNativeUnion".to_string()]);
    if needs_struct_import {
        com_imports.insert("DynComNativeStruct".to_string());
    }
    com_imports.extend(handle_imports);
    out.push_str(&format!(
        "from dynwinrt.com import {}\n",
        com_imports.into_iter().collect::<Vec<_>>().join(", ")
    ));
    for ((en_ns, en_name), local) in &enum_imports {
        let rel = relative_module_import(&layout.namespace, en_ns, en_name);
        out.push_str(&format!("from {rel} import {local} as {local}\n"));
    }
    for ((n_ns, n_name), local) in &nested_imports {
        let rel = relative_module_import(&layout.namespace, n_ns, n_name);
        out.push_str(&format!("from {rel} import {local} as {local}\n"));
    }
    out.push('\n');
    out.push_str("if sys.version_info >= (3, 12):\n");
    out.push_str("    from collections.abc import Buffer as _Buffer\n");
    out.push_str("else:\n");
    out.push_str("    _Buffer: TypeAlias = Any\n\n");
    if needs_guid {
        out.push_str("_GuidLike: TypeAlias = WinGUID | UUID | str\n\n");
    }
    out.push_str(&format!("{layout_var}: Final[str]\n\n"));
    out.push_str(&format!("__all__ = [\"{name}\", \"create_{snake}\"]\n\n"));
    out.push_str(&format!(
        "@final\nclass {name}:\n\
         \x20   __slots__ = (\"_union\",)\n\
         \x20   def __init__(self, active_field: Literal[{fields}], data: _Buffer | None = ...) -> None: ...\n\
         \x20   @classmethod\n\
         \x20   def zeroed(cls, active_field: Literal[{fields}]) -> {name}: ...\n\
         \x20   @classmethod\n\
         \x20   def from_bytes(cls, active_field: Literal[{fields}], data: _Buffer) -> {name}: ...\n\
         \x20   @classmethod\n\
         \x20   def from_native(cls, native: DynComNativeUnion) -> {name}: ...\n\
         \x20   @classmethod\n\
         \x20   def _from_native(cls, native: DynComNativeUnion) -> {name}: ...\n\
         \x20   @property\n\
         \x20   def native_union(self) -> DynComNativeUnion: ...\n\
         \x20   @property\n\
         \x20   def name(self) -> str: ...\n\
         \x20   @property\n\
         \x20   def active_field(self) -> str | None: ...\n\
         \x20   @property\n\
         \x20   def byte_size(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def alignment(self) -> int: ...\n\
         \x20   @property\n\
         \x20   def field_names(self) -> tuple[str, ...]: ...\n\
         \x20   @property\n\
         \x20   def descriptor(self) -> str: ...\n\
         \x20   @property\n\
         \x20   def is_released(self) -> bool: ...\n\
         {props_pyi}\
         \x20   def get_field(self, field: Literal[{fields}] | None = ...) -> Any: ...\n\
         \x20   def set_field(self, field: Literal[{fields}], value: Any) -> None: ...\n\
         \x20   def to_bytes(self) -> bytes: ...\n\
         \x20   def clone(self) -> {name}: ...\n\
         \x20   def copy(self) -> {name}: ...\n\
         \x20   def __copy__(self) -> {name}: ...\n\
         \x20   def release(self) -> None: ...\n\
         \x20   def __enter__(self) -> {name}: ...\n\
         \x20   def __exit__(\n\
         \x20       self,\n\
         \x20       exc_type: type[BaseException] | None,\n\
         \x20       exc_value: BaseException | None,\n\
         \x20       traceback: TracebackType | None,\n\
         \x20   ) -> Literal[False]: ...\n\n\
         def create_{snake}(active_field: Literal[{fields}], data: _Buffer | None = ...) -> {name}: ...\n"
    ));
    out
}

pub(super) fn render_interface_pyi(
    meta: &PyProjectedInterface,
    native_pods: &[NativePodLayout],
    native_pod_arrays: &BTreeSet<(String, String)>,
    native_unions: &[NativeUnionLayout],
) -> String {
    let mut methods_body = String::new();
    let mut emitted_groups = BTreeSet::new();

    for py_method in &meta.methods {
        let method = &py_method.semantic;
        if let Some(overload) = &py_method.overload {
            if !emitted_groups.insert(overload.public_name.clone()) {
                continue;
            }
            let group: Vec<&PyProjectedMethod> = meta
                .methods
                .iter()
                .filter(|candidate| {
                    candidate
                        .overload
                        .as_ref()
                        .is_some_and(|cand| cand.public_name == overload.public_name)
                })
                .collect();
            let ordered = sort_overload_branches(&group);
            for (idx, group_method) in ordered.iter().enumerate() {
                let params = pyi_params(&group_method.semantic);
                let ret = pyi_return_type(&group_method.semantic);
                // If a Bool overload precedes an Int overload in the same
                // arity bucket with an incompatible return type, PEP 484
                // treats `bool` as a subtype of `SupportsIndex`/`int`.
                let needs_overlap_ignore = matches!(
                    group_method.overload.as_ref().map(|o| o.dispatch),
                    Some(PyOverloadDispatch::ArityAndShape {
                        shape: PyDispatchShape::Bool,
                        ..
                    })
                ) && ordered[idx + 1..].iter().any(|later| {
                    input_params(&later.semantic).len()
                        == input_params(&group_method.semantic).len()
                        && matches!(
                            later.overload.as_ref().map(|o| o.dispatch),
                            Some(PyOverloadDispatch::ArityAndShape {
                                shape: PyDispatchShape::Int,
                                ..
                            })
                        )
                        && pyi_return_type(&later.semantic) != ret
                });
                methods_body.push_str("    @overload\n");
                let sig = if params.is_empty() {
                    format!("    def {}(self) -> {ret}: ...", overload.public_name)
                } else {
                    format!(
                        "    def {}(self, {}, /) -> {ret}: ...",
                        overload.public_name,
                        params.join(", ")
                    )
                };
                if needs_overlap_ignore {
                    methods_body.push_str(&format!("{sig}  # type: ignore[overload-overlap]\n"));
                } else {
                    methods_body.push_str(&format!("{sig}\n"));
                }
            }
            continue;
        }

        match &method.kind {
            ProjectedComMethodKind::RestrictedActivation { .. } => {
                methods_body.push_str(&format!(
                    "    def {}(self, interface_cls: type[_T]) -> _T: ...\n",
                    py_method.py_name
                ));
            }
            ProjectedComMethodKind::FlagSelectedString {
                discriminator_param_index,
                capacity_param_index,
                string_flags,
                validation_flag,
                ..
            } => {
                let inputs = input_params(method);
                let names = surface_param_names(&inputs);
                let find_surface = |param_index: usize| {
                    inputs
                        .iter()
                        .position(|(index, _)| *index == param_index)
                        .expect("flag-selected input must remain visible")
                };
                let id_param_index = inputs
                    .iter()
                    .map(|(index, _)| *index)
                    .find(|index| {
                        *index != *discriminator_param_index && *index != *capacity_param_index
                    })
                    .expect("flag-selected string contract requires an identifier input");
                let id_surface = find_surface(id_param_index);
                let disc_surface = find_surface(*discriminator_param_index);
                let cap_surface = find_surface(*capacity_param_index);
                let id_name = &names[id_surface];
                let id_type = param_input_type_pyi(&method.params[id_param_index]);
                let disc_name = &names[disc_surface];
                let cap_name = &names[cap_surface];
                methods_body.push_str("    @overload\n");
                methods_body.push_str(&format!(
                    "    def {}(self, {id_name}: {id_type}, {disc_name}: Literal[{}, {}], {cap_name}: SupportsIndex = ...) -> str: ...\n",
                    py_method.py_name, string_flags[0], string_flags[1]
                ));
                methods_body.push_str("    @overload\n");
                methods_body.push_str(&format!(
                    "    def {}(self, {id_name}: {id_type}, {disc_name}: Literal[{validation_flag}], {cap_name}: SupportsIndex = ...) -> bool: ...\n",
                    py_method.py_name
                ));
            }
            ProjectedComMethodKind::ConditionalInterfaceOutput {
                public_input_param_indices,
                synchronous_output_param_index,
                semisynchronous_output_param_index,
                ..
            } => {
                let public_indices = public_input_param_indices
                    .iter()
                    .copied()
                    .flatten()
                    .collect::<Vec<_>>();
                let public_names = py_unique_param_names(
                    public_indices
                        .iter()
                        .map(|index| method.params[*index].name.as_str()),
                );
                let public_params = public_indices
                    .iter()
                    .zip(&public_names)
                    .map(|(index, name)| {
                        format!("{name}: {}", param_input_type_pyi(&method.params[*index]))
                    })
                    .collect::<Vec<_>>();
                let prefix = if public_params.is_empty() {
                    String::new()
                } else {
                    format!("{}, ", public_params.join(", "))
                };
                let return_type = |output: Option<usize>| {
                    output.map_or_else(
                        || "None".into(),
                        |parameter_index| {
                            let result = method
                                .results
                                .iter()
                                .find(|result| {
                                    result.source == ResultSource::Param(parameter_index)
                                })
                                .expect("conditional output result");
                            result_type_pyi(result)
                        },
                    )
                };
                methods_body.push_str("    @overload\n");
                methods_body.push_str(&format!(
                    "    def {}(self, {prefix}*, mode: Literal['sync']) -> {}: ...\n",
                    py_method.py_name,
                    return_type(*synchronous_output_param_index)
                ));
                methods_body.push_str("    @overload\n");
                methods_body.push_str(&format!(
                    "    def {}(self, {prefix}*, mode: Literal['semisync']) -> {}: ...\n",
                    py_method.py_name,
                    return_type(*semisynchronous_output_param_index)
                ));
            }
            ProjectedComMethodKind::Normal
            | ProjectedComMethodKind::Automation { .. }
            | ProjectedComMethodKind::FlagRequiredPointers { .. }
            | ProjectedComMethodKind::FixedCapacityBytes { .. }
            | ProjectedComMethodKind::CallerOutputArray { .. }
            | ProjectedComMethodKind::BorrowedStgMediumInput { .. }
            | ProjectedComMethodKind::PreservedStgMediumInOut { .. }
            | ProjectedComMethodKind::CanonicalFormatEtc { .. } => {
                let params = pyi_params(method);
                let ret = pyi_return_type(method);
                emit_method_stub(&mut methods_body, &py_method.py_name, &params, &ret);
            }
            ProjectedComMethodKind::AudioFormatSupport { .. } => {
                let params = pyi_params(method);
                emit_method_stub(
                    &mut methods_body,
                    &py_method.py_name,
                    &params,
                    "tuple[int, DynComAudioFormat | None]",
                );
            }
            ProjectedComMethodKind::CallerSuppliedDynamicIid {
                iid_param_index, ..
            } => {
                let params = pyi_dynamic_iid_params(method, *iid_param_index);
                let ret = pyi_return_type(method);
                emit_method_stub(&mut methods_body, &py_method.py_name, &params, &ret);
            }
            ProjectedComMethodKind::SynthesizedGetForWindow {
                output_param_index, ..
            } => {
                let params = pyi_params(method);
                let ret = if method.results.len() == 1 {
                    "DynWinRTValue".into()
                } else {
                    let parts = method
                        .results
                        .iter()
                        .map(|result| {
                            if result.source == ResultSource::Param(*output_param_index) {
                                "DynWinRTValue".into()
                            } else {
                                method_result_type_pyi(method, result)
                            }
                        })
                        .collect::<Vec<_>>();
                    format!("tuple[{}]", parts.join(", "))
                };
                emit_method_stub(&mut methods_body, &py_method.py_name, &params, &ret);
            }
            ProjectedComMethodKind::DispatchInvoke { .. } => {
                let mut params = pyi_params(method);
                params.push("*".into());
                params.push("result: bool = ...".into());
                params.push("excep_info: bool = ...".into());
                params.push("arg_err: bool = ...".into());
                emit_method_stub(
                    &mut methods_body,
                    &py_method.py_name,
                    &params,
                    "DynComVariant | None",
                );
            }
            ProjectedComMethodKind::EnumeratorNext { timed, .. } => {
                let mut params = vec!["count: SupportsIndex".into()];
                if *timed {
                    params.insert(0, "timeout: SupportsIndex".into());
                }
                let ret = pyi_return_type(method);
                emit_method_stub(&mut methods_body, &py_method.py_name, &params, &ret);
            }
        }
    }

    let mut borrowed_body = String::new();
    if let Some(copy) = meta
        .borrowed_storage
        .as_ref()
        .and_then(|storage| storage.copy.as_ref())
    {
        for operation in &copy.operations {
            let params = match operation.arguments {
                CopyArguments::None => "",
                CopyArguments::Bytes => ", data: _Buffer",
                CopyArguments::Frames => ", frames: SupportsIndex",
                CopyArguments::Rectangle => {
                    ", x: SupportsIndex, y: SupportsIndex, width: SupportsIndex, height: SupportsIndex"
                }
            };
            let ret = match operation.result {
                CopyResult::Void => "None",
                CopyResult::Bytes => "bytes",
                CopyResult::Packet => "DynComCapturePacketCopy | None",
                CopyResult::Bitmap => "DynComBitmapCopy",
            };
            borrowed_body.push_str(&format!(
                "    def {}(self{params}) -> {ret}: ...\n",
                operation.name
            ));
        }
    }

    let mut sink_defs = String::new();
    let mut sink_class_methods = String::new();
    if let Some(sink) = &meta.sink {
        sink_defs.push_str(&format!("class {}Handlers(Protocol):\n", meta.name));
        let mut dict_lines = String::new();
        for sink_method in &sink.methods {
            let method = &meta
                .methods
                .iter()
                .find(|method| method.semantic.vtable_index == sink_method.vtable_index)
                .expect("validated sink method")
                .semantic;
            let inputs = input_params(method);
            let names = surface_param_names(&inputs);
            let param_types: Vec<String> = inputs
                .iter()
                .map(|(_, param)| callback_param_type_pyi(param))
                .collect();
            let ret = pyi_sink_return_type(method, sink_method);
            if inputs.is_empty() {
                sink_defs.push_str(&format!(
                    "    def {}(self) -> {ret}: ...\n",
                    sink_method.handler_name
                ));
            } else {
                let sig_params = names
                    .iter()
                    .zip(&param_types)
                    .map(|(name, typ)| format!("{name}: {typ}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                sink_defs.push_str(&format!(
                    "    def {}(self, {sig_params}, /) -> {ret}: ...\n",
                    sink_method.handler_name
                ));
            }
            dict_lines.push_str(&format!(
                "    {}: Callable[[{}], {ret}]\n",
                sink_method.handler_name,
                param_types.join(", ")
            ));
        }
        sink_defs.push('\n');
        sink_defs.push_str(&format!("class _{}HandlerMap(TypedDict):\n", meta.name));
        sink_defs.push_str(&dict_lines);
        sink_defs.push('\n');

        sink_class_methods.push_str("    @property\n");
        sink_class_methods.push_str("    def native_value(self) -> DynComValue: ...\n");
        sink_class_methods.push_str("    @property\n");
        sink_class_methods.push_str("    def sink_handle(self) -> DynComSinkHandle | None: ...\n");
        sink_class_methods
            .push_str("    def as_interface(self, interface_cls: type[_T]) -> _T: ...\n");
        sink_class_methods.push_str("    @classmethod\n");
        sink_class_methods.push_str(&format!(
            "    def implementation(cls, handlers: {0}Handlers | _{0}HandlerMap) -> ComImplementationDescriptor: ...\n",
            meta.name
        ));
        sink_class_methods.push_str("    @classmethod\n");
        sink_class_methods.push_str(&format!(
            "    def implement(cls, handlers: {0}Handlers | _{0}HandlerMap, *additional: ComImplementationDescriptor) -> Self: ...\n",
            meta.name
        ));
    }

    let pointer_aliases = collect_pointer_aliases(meta);
    let scalar_aliases = collect_scalar_aliases(meta);
    let runtime_types = collect_runtime_types(meta);
    let enumerator_interfaces = collect_enumerator_interfaces(meta)
        .into_iter()
        .filter(|interface| interface.name != meta.name || interface.namespace != meta.namespace)
        .collect::<Vec<_>>();

    let mut aliases_body = String::new();
    for (name, underlying) in &scalar_aliases {
        aliases_body.push_str(&format!(
            "{name}: TypeAlias = {}\n",
            scalar_type_pyi(*underlying)
        ));
    }
    let mut branded_handle_imports = BTreeSet::new();
    for (name, kind) in &pointer_aliases {
        match kind {
            PointerAliasKind::HandleValue if is_known_branded_handle_name(name) => {
                branded_handle_imports.insert(name.clone());
                for extra in handle_input_symbols_pyi(name) {
                    branded_handle_imports.insert((*extra).to_string());
                }
            }
            PointerAliasKind::HandleValue => {
                aliases_body.push_str(&format!("{name}: TypeAlias = SupportsIndex\n"));
            }
            PointerAliasKind::DataPointer => {
                aliases_body.push_str(&format!("{name}: TypeAlias = _Buffer\n"));
            }
            PointerAliasKind::StringPointer(StringEncoding::Wide)
            | PointerAliasKind::StringPointer(StringEncoding::Ansi) => {
                aliases_body.push_str(&format!("{name}: TypeAlias = str\n"));
            }
        }
    }
    for py_method in &meta.methods {
        for result in &py_method.semantic.results {
            if matches!(result.conversion, ResultConversion::OwnedHandle(_))
                && let ComType::PointerAlias {
                    name,
                    kind: PointerAliasKind::HandleValue,
                    ..
                } = &result.typ
                && is_known_branded_handle_name(name)
            {
                branded_handle_imports.insert(name.clone());
            }
        }
    }

    let probe = format!(
        "{aliases_body}\n{sink_defs}\n{sink_class_methods}\n{borrowed_body}\n{methods_body}"
    );
    let runtime_types: Vec<&'static str> = runtime_types
        .into_iter()
        .filter(|typ| probe.contains(typ))
        .collect();
    let branded_handle_imports: Vec<String> = branded_handle_imports
        .into_iter()
        .filter(|name| probe.contains(name.as_str()))
        .collect();
    let needs_buffer = probe.contains("_Buffer");
    let needs_guid_like = probe.contains("_GuidLike");
    let needs_com_input = probe.contains("_ComInput");
    let needs_callable = probe.contains("Callable[");
    let needs_sequence = probe.contains("Sequence[");
    let needs_supports_index = probe.contains("SupportsIndex");
    let needs_overload = probe.contains("@overload");
    let needs_type_var = probe.contains("_T");
    let needs_typed_dict = probe.contains("TypedDict");
    let needs_protocol = needs_com_input || meta.sink.is_some();
    let needs_sink_result = probe.contains("ComSinkResult[");
    let needs_type_alias =
        needs_buffer || needs_guid_like || needs_com_input || !aliases_body.is_empty();

    let mut out = String::new();
    out.push_str(GENERATED_HEADER);
    out.push_str("from __future__ import annotations\n\n");
    if needs_buffer {
        out.push_str("import sys\n");
    }
    let mut abc_imports = BTreeSet::new();
    if needs_callable {
        abc_imports.insert("Callable");
    }
    if needs_sequence {
        abc_imports.insert("Sequence");
    }
    if !abc_imports.is_empty() {
        out.push_str(&format!(
            "from collections.abc import {}\n",
            abc_imports.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    out.push_str("from types import TracebackType\n");

    let mut typing_imports = BTreeSet::from(["ClassVar", "Final", "Literal", "Self"]);
    if needs_buffer {
        typing_imports.insert("Any");
    }
    if needs_protocol {
        typing_imports.insert("Protocol");
    }
    if needs_supports_index {
        typing_imports.insert("SupportsIndex");
    }
    if needs_type_alias {
        typing_imports.insert("TypeAlias");
    }
    if needs_typed_dict {
        typing_imports.insert("TypedDict");
    }
    if needs_type_var {
        typing_imports.insert("TypeVar");
    }
    if needs_overload {
        typing_imports.insert("overload");
    }
    out.push_str(&format!(
        "from typing import {}\n",
        typing_imports.into_iter().collect::<Vec<_>>().join(", ")
    ));
    if needs_guid_like {
        out.push_str("from uuid import UUID\n");
    }
    out.push('\n');
    out.push_str("from dynwinrt import DynWinRTValue, WinGUID\n");
    let mut com_import_clauses = Vec::new();
    for typ in &runtime_types {
        com_import_clauses.push((*typ).to_string());
    }
    for handle in &branded_handle_imports {
        com_import_clauses.push(format!("{handle} as {handle}"));
    }
    if !com_import_clauses.is_empty() {
        out.push_str(&format!(
            "from dynwinrt.com import {}\n",
            com_import_clauses.join(", ")
        ));
    }
    out.push_str("from dynwinrt.com.abi import DynComValue\n");
    if meta.sink.is_some() {
        let mut rt_imports = vec!["ComImplementationDescriptor"];
        if needs_sink_result {
            rt_imports.push("ComSinkResult");
        }
        out.push_str(&format!(
            "from {} import {}\n",
            com_runtime_relative_import(&meta.namespace),
            rt_imports.join(", ")
        ));
    }

    for en in &meta.referenced_enums {
        if probe.contains(&en.name) {
            let import = relative_module_import(&meta.namespace, &en.namespace, &en.name);
            out.push_str(&format!("from {import} import {0} as {0}\n", en.name));
        }
    }
    for interface in &enumerator_interfaces {
        let import = relative_module_import(&meta.namespace, &interface.namespace, &interface.name);
        out.push_str(&format!(
            "from {import} import {0} as {0}\n",
            interface.name
        ));
    }
    for layout in native_pods {
        let import = relative_module_import(&meta.namespace, &layout.namespace, &layout.name);
        let snake = to_snake_case(&layout.name);
        if native_pod_arrays.contains(&(layout.namespace.clone(), layout.name.clone())) {
            out.push_str(&format!(
                "from {import} import {0} as {0}, {0}Array as {0}Array, create_{snake} as create_{snake}, create_{snake}_array as create_{snake}_array\n",
                layout.name
            ));
        } else {
            out.push_str(&format!(
                "from {import} import {0} as {0}, create_{snake} as create_{snake}\n",
                layout.name
            ));
        }
    }
    for layout in native_unions {
        let import = relative_module_import(&meta.namespace, &layout.namespace, &layout.name);
        let snake = to_snake_case(&layout.name);
        out.push_str(&format!(
            "from {import} import {0} as {0}, create_{snake} as create_{snake}\n",
            layout.name
        ));
    }

    out.push('\n');
    if needs_buffer {
        out.push_str("if sys.version_info >= (3, 12):\n");
        out.push_str("    from collections.abc import Buffer as _Buffer\n");
        out.push_str("else:\n");
        out.push_str("    _Buffer: TypeAlias = Any\n\n");
    }
    if needs_guid_like {
        out.push_str("_GuidLike: TypeAlias = WinGUID | UUID | str\n");
    }
    if needs_com_input {
        out.push_str("class _ComObjectLike(Protocol):\n");
        out.push_str("    _obj: DynComValue\n");
        out.push_str("_ComInput: TypeAlias = DynComValue | _ComObjectLike\n");
    }
    if needs_type_var {
        out.push_str("_T = TypeVar(\"_T\")\n");
    }
    if !aliases_body.is_empty() {
        out.push_str(&aliases_body);
    }
    if needs_guid_like || needs_com_input || needs_type_var || !aliases_body.is_empty() {
        out.push('\n');
    }

    let mut exports = vec![format!("IID_{}", meta.name), meta.name.clone()];
    if meta.sink.is_some() {
        exports.push(format!("{}Handlers", meta.name));
    }
    for layout in native_pods {
        let snake = to_snake_case(&layout.name);
        exports.push(layout.name.clone());
        exports.push(format!("create_{snake}"));
        if native_pod_arrays.contains(&(layout.namespace.clone(), layout.name.clone())) {
            exports.push(format!("{}Array", layout.name));
            exports.push(format!("create_{snake}_array"));
        }
    }
    for layout in native_unions {
        let snake = to_snake_case(&layout.name);
        exports.push(layout.name.clone());
        exports.push(format!("create_{snake}"));
    }
    let exports_literal = exports
        .iter()
        .map(|name| py_string_literal(name))
        .collect::<Vec<_>>()
        .join(", ");

    out.push_str(&format!("IID_{}: Final[WinGUID]\n\n", meta.name));
    out.push_str(&format!("__all__ = [{exports_literal}]\n\n"));
    if !sink_defs.is_empty() {
        out.push_str(&sink_defs);
    }

    out.push_str(&format!("class {}:\n", meta.name));
    out.push_str("    IID: ClassVar[WinGUID]\n");
    out.push_str("    _obj: DynComValue\n");
    out.push_str(
        "    def __init__(self, obj: DynComValue | DynWinRTValue | object) -> None: ...\n",
    );
    out.push_str("    @classmethod\n");
    out.push_str("    def _from_com_native(cls, obj: DynComValue) -> Self: ...\n");
    out.push_str("    @classmethod\n");
    out.push_str(
        "    def from_value(cls, value: DynComValue | DynWinRTValue | object) -> Self: ...\n",
    );
    out.push_str(&sink_class_methods);
    out.push_str("    def release(self) -> None: ...\n");
    out.push_str("    def __enter__(self) -> Self: ...\n");
    out.push_str("    def __exit__(\n");
    out.push_str("        self,\n");
    out.push_str("        exc_type: type[BaseException] | None,\n");
    out.push_str("        exc_value: BaseException | None,\n");
    out.push_str("        traceback: TracebackType | None,\n");
    out.push_str("    ) -> Literal[False]: ...\n");
    match &meta.activation {
        ActivationPlan::None | ActivationPlan::Coclass { .. } => {}
        ActivationPlan::WinRtFactory { .. } => {
            out.push_str("    @classmethod\n");
            out.push_str("    def create(cls) -> Self: ...\n");
        }
    }
    out.push_str(&borrowed_body);
    out.push_str(&methods_body);
    out
}

fn pyi_sink_return_type(
    method: &ProjectedComMethod,
    sink_method: &PyProjectedSinkMethod,
) -> String {
    let output_types: Vec<String> = method
        .results
        .iter()
        .filter(|result| matches!(result.source, ResultSource::Param(_)))
        .map(|result| callback_output_type_pyi(method, result))
        .collect();
    match sink_method.return_convention {
        ComSinkReturnConvention::HResult => match sink_method.output_count {
            0 => "SupportsIndex | None".into(),
            1 => {
                let value = &output_types[0];
                format!("{value} | tuple[SupportsIndex, {value}]")
            }
            _ => {
                let tuple_type = format!("tuple[{}]", output_types.join(", "));
                format!("{tuple_type} | ComSinkResult[{tuple_type}]")
            }
        },
        ComSinkReturnConvention::SemanticHResult => {
            if sink_method.output_count == 0 {
                "SupportsIndex".into()
            } else {
                format!("tuple[SupportsIndex, {}]", output_types.join(", "))
            }
        }
        ComSinkReturnConvention::Void => match sink_method.output_count {
            0 => "None".into(),
            1 => output_types[0].clone(),
            _ => format!("tuple[{}]", output_types.join(", ")),
        },
        ComSinkReturnConvention::Direct => {
            let direct = method
                .results
                .iter()
                .find(|result| matches!(result.source, ResultSource::DirectReturn))
                .expect("validated direct sink return");
            let direct_type = callback_output_type_pyi(method, direct);
            if sink_method.output_count == 0 {
                direct_type
            } else {
                let mut all = vec![direct_type];
                all.extend(output_types);
                format!("tuple[{}]", all.join(", "))
            }
        }
    }
}

fn emit_method_stub(out: &mut String, py_name: &str, params: &[String], ret: &str) {
    if params.is_empty() {
        out.push_str(&format!("    def {py_name}(self) -> {ret}: ...\n"));
    } else {
        out.push_str(&format!(
            "    def {py_name}(self, {}) -> {ret}: ...\n",
            params.join(", ")
        ));
    }
}

fn pyi_params(method: &ProjectedComMethod) -> Vec<String> {
    let inputs = input_params(method);
    let names = surface_param_names(&inputs);
    inputs
        .iter()
        .zip(&names)
        .map(|((index, param), name)| {
            let typ = match &method.kind {
                ProjectedComMethodKind::FixedCapacityBytes { guid_param_index }
                    if *index == *guid_param_index =>
                {
                    "_GuidLike".into()
                }
                ProjectedComMethodKind::Normal
                | ProjectedComMethodKind::Automation { .. }
                | ProjectedComMethodKind::FlagRequiredPointers { .. }
                | ProjectedComMethodKind::RestrictedActivation { .. }
                | ProjectedComMethodKind::FixedCapacityBytes { .. }
                | ProjectedComMethodKind::CallerSuppliedDynamicIid { .. }
                | ProjectedComMethodKind::SynthesizedGetForWindow { .. }
                | ProjectedComMethodKind::DispatchInvoke { .. }
                | ProjectedComMethodKind::EnumeratorNext { .. }
                | ProjectedComMethodKind::CallerOutputArray { .. }
                | ProjectedComMethodKind::FlagSelectedString { .. }
                | ProjectedComMethodKind::ConditionalInterfaceOutput { .. }
                | ProjectedComMethodKind::BorrowedStgMediumInput { .. }
                | ProjectedComMethodKind::AudioFormatSupport { .. }
                | ProjectedComMethodKind::PreservedStgMediumInOut { .. }
                | ProjectedComMethodKind::CanonicalFormatEtc { .. } => param_input_type_pyi(param),
            };
            if method
                .string_buffer
                .as_ref()
                .is_some_and(|plan| plan.optional_param_indices.contains(index))
            {
                format!("{name}: {typ} = ...")
            } else {
                format!("{name}: {typ}")
            }
        })
        .collect()
}

fn pyi_dynamic_iid_params(method: &ProjectedComMethod, iid_param_index: usize) -> Vec<String> {
    let inputs = input_params(method);
    let names = surface_param_names(&inputs);
    inputs
        .iter()
        .zip(&names)
        .map(|((index, param), name)| {
            let typ = if *index == iid_param_index {
                "_GuidLike".into()
            } else {
                param_input_type_pyi(param)
            };
            format!("{name}: {typ}")
        })
        .collect()
}

fn pyi_return_type(method: &ProjectedComMethod) -> String {
    if let ProjectedComMethodKind::Automation {
        empty_status: Some(status),
        ..
    } = method.kind
    {
        let outputs = method.results[1..]
            .iter()
            .map(|result| method_result_type_pyi(method, result))
            .collect::<Vec<_>>()
            .join(", ");
        return format!("tuple[Literal[0], {outputs}] | tuple[Literal[{status}]]");
    }
    if method.string_buffer.is_some() {
        return if method.results.is_empty() {
            "str".into()
        } else {
            let rest = method
                .results
                .iter()
                .map(|result| method_result_type_pyi(method, result))
                .collect::<Vec<_>>()
                .join(", ");
            format!("tuple[str, {rest}]")
        };
    }
    match method.results.len() {
        0 => "None".into(),
        1 => method_result_type_pyi(method, &method.results[0]),
        _ => format!(
            "tuple[{}]",
            method
                .results
                .iter()
                .map(|result| method_result_type_pyi(method, result))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn collect_runtime_types(meta: &PyProjectedInterface) -> Vec<&'static str> {
    let mut types = BTreeSet::new();
    if meta.sink.is_some() {
        types.insert("DynComSinkHandle");
    }
    if let Some(copy) = meta
        .borrowed_storage
        .as_ref()
        .and_then(|storage| storage.copy.as_ref())
    {
        for operation in &copy.operations {
            match operation.result {
                CopyResult::Packet => {
                    types.insert("DynComCapturePacketCopy");
                }
                CopyResult::Bitmap => {
                    types.insert("DynComBitmapCopy");
                }
                CopyResult::Void | CopyResult::Bytes => {}
            }
        }
    }
    for py_method in &meta.methods {
        let method = &py_method.semantic;
        for result in &method.results {
            match result.conversion {
                ResultConversion::OwnedHandle(_) => {
                    types.insert("DynComOwnedHandle");
                }
                ResultConversion::CoTaskMemData
                | ResultConversion::MallocAllocation
                | ResultConversion::MallocReallocation => {
                    types.insert("DynComAllocation");
                }
                ResultConversion::Variant => {
                    types.insert("DynComVariant");
                }
                ResultConversion::SafeArray => {
                    types.insert("DynComSafeArray");
                }
                ResultConversion::PropVariant => {
                    types.insert("DynComPropVariant");
                }
                ResultConversion::ExcepInfo => {
                    types.insert("DynComExcepInfo");
                }
                ResultConversion::StatStg => {
                    types.insert("DynComStatStg");
                }
                ResultConversion::FormatEtc => {
                    types.insert("DynComFormatEtc");
                }
                ResultConversion::StgMedium => {
                    types.insert("DynComStgMedium");
                }
                ResultConversion::AudioFormat => {
                    types.insert("DynComAudioFormat");
                }
                ResultConversion::Value
                | ResultConversion::BorrowedHandle
                | ResultConversion::ManagedCom
                | ResultConversion::Bstr
                | ResultConversion::CoTaskMemString(_)
                | ResultConversion::HString
                | ResultConversion::DynamicIidAdoption
                | ResultConversion::Buffer
                | ResultConversion::PlainArray
                | ResultConversion::EnumeratorArray { .. }
                | ResultConversion::OwningArray { .. } => {}
            }
        }
        for typ in method
            .params
            .iter()
            .map(|param| &param.typ)
            .chain(method.results.iter().map(|result| &result.typ))
        {
            match typ {
                ComType::Variant | ComType::VariantByValue => {
                    types.insert("DynComVariant");
                }
                ComType::SafeArray { .. } => {
                    types.insert("DynComSafeArray");
                }
                ComType::PropVariant => {
                    types.insert("DynComPropVariant");
                }
                ComType::DispatchParams => {
                    types.insert("DynComDispatchParams");
                }
                ComType::ExcepInfo => {
                    types.insert("DynComExcepInfo");
                }
                ComType::StatStg => {
                    types.insert("DynComStatStg");
                }
                ComType::FormatEtc => {
                    types.insert("DynComFormatEtc");
                }
                ComType::StgMedium => {
                    types.insert("DynComStgMedium");
                }
                ComType::AudioFormat => {
                    types.insert("DynComAudioFormat");
                }
                ComType::AllocatorPointer
                | ComType::ConsumedAllocatorPointer
                | ComType::InspectedAllocatorPointer => {
                    types.insert("DynComAllocation");
                }
                ComType::OwningArray { element, .. } => {
                    if matches!(element.as_ref(), ComType::Variant) {
                        types.insert("DynComVariant");
                    }
                }
                ComType::Primitive(_)
                | ComType::NativeIsize
                | ComType::NativeUsize
                | ComType::Win32Bool
                | ComType::HResult
                | ComType::Guid
                | ComType::GuidPointer
                | ComType::HString
                | ComType::Enum { .. }
                | ComType::ScalarAlias { .. }
                | ComType::RawPointer
                | ComType::ExactNullPointer
                | ComType::PointerAlias { .. }
                | ComType::NativePod { .. }
                | ComType::NativePodPointer { .. }
                | ComType::NativeUnionPointer { .. }
                | ComType::Bstr
                | ComType::ManagedInterface { .. }
                | ComType::CoTaskMemWideString
                | ComType::StringArray { .. }
                | ComType::TypedBuffer { .. } => {}
            }
        }
    }
    types.into_iter().collect()
}
