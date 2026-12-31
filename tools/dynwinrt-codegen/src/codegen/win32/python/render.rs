// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python `.py` runtime module renderer for Flat Win32 bindings.
//!
//! Enforces the strict 3-layer boundary: generated safe Python Win32 files
//! import ONLY from `dynwinrt.win32` and `dynwinrt.win32.abi` and NEVER
//! reference `dynwinrt.win32.unsafe`.

use std::collections::{BTreeMap, BTreeSet};

use super::super::shared::{
    ir::{CallingConvention, Enumeration, EnumerationKind, SuccessRule},
    lower::direct_scalar_return_delivery_guaranteed,
    metadata::{
        abi_name, calling_convention_name, cleanup_name, contract_ids, direction_name,
        handle_input_family, native_layout_descriptor_json, scalar_pointer_alignment,
        scalar_pointer_kind, subsystem_name, success_name,
    },
};
use super::ir::{
    AbiType, AsyncIoKind, Cleanup, Direction, EnumDefinition, NativeBuilderFieldKind,
    NativeFieldType, NativeLayout, NativeOutputFieldKind, NativeScalar, PodFieldKey,
    PodFieldSemantics, PyAsyncFunction, PyConstantValue, PyConversion, PyFunction,
    PyInputExpression, PyNativeBuilder, PyOpaqueLayout, PyParameter, PyPodStruct, PyProjectedApis,
    PyReturnShape, PySurfaceType, RuntimePlan, StringEncoding, Subsystem,
};
use super::naming::{
    is_runtime_shared_handle, py_enum_member_name, py_string_literal, py_subsystem_initializer_name,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedPyOutput {
    pub py: String,
    pub pyi: String,
    pub exports: Vec<String>,
}

pub(crate) fn collect_subsystems(apis: &PyProjectedApis) -> BTreeSet<Subsystem> {
    apis.functions
        .iter()
        .filter_map(|function| function.subsystem)
        .collect()
}

pub(crate) fn find_native_builder<'a>(
    apis: &'a PyProjectedApis,
    layout: &NativeLayout,
) -> Option<&'a PyNativeBuilder> {
    apis.native_builders.iter().find(|builder| {
        builder.layout_namespace == layout.namespace && builder.layout_name == layout.name
    })
}

pub(crate) fn layout_symbol_map(apis: &PyProjectedApis) -> BTreeMap<(String, String), String> {
    apis.native_layouts
        .iter()
        .map(|(symbol, layout)| {
            (
                (layout.namespace.clone(), layout.name.clone()),
                symbol.clone(),
            )
        })
        .collect()
}

pub(super) fn enumeration_signature(
    f: &Enumeration,
    symbols: &BTreeMap<(String, String), String>,
) -> String {
    match f.kind {
        EnumerationKind::Windows => "() -> list[HWND]".into(),
        EnumerationKind::ChildWindows => {
            "(parent: HWND | _DynWin32Resource[HWND] | None) -> list[HWND]".into()
        }
        EnumerationKind::ThreadWindows => "(thread_id: int) -> list[HWND]".into(),
        EnumerationKind::DisplayMonitors => {
            let layout = f.rect.as_ref().expect("validated monitor RECT");
            let rect = &symbols[&(layout.namespace.clone(), layout.name.clone())];
            format!(
                "(hdc: HDC | _DynWin32Resource[HDC] | None, clip: {rect} | None) -> list[tuple[HMONITOR, {rect}]]"
            )
        }
    }
}

pub(crate) fn collect_handles(apis: &PyProjectedApis) -> BTreeSet<String> {
    let mut raw_handles = BTreeSet::new();
    for f in &apis.enumerations {
        raw_handles.extend(f.kind.handles().iter().map(|s| s.to_string()));
    }
    if !apis.async_functions.is_empty() {
        raw_handles.insert("HANDLE".to_string());
    }
    let collect_surface = |typ: &PySurfaceType, out: &mut BTreeSet<String>| match typ {
        PySurfaceType::Handle(name)
        | PySurfaceType::RawHandle(name)
        | PySurfaceType::ManagedResource(Some(name))
        | PySurfaceType::Resource(Some(name))
        | PySurfaceType::ResourceOrHandle(Some(name)) => {
            out.insert(name.clone());
        }
        _ => {}
    };
    for function in &apis.functions {
        for parameter in &function.parameters {
            collect_surface(&parameter.typ, &mut raw_handles);
        }
        match &function.return_shape {
            PyReturnShape::Direct { typ, .. } => collect_surface(typ, &mut raw_handles),
            PyReturnShape::Structured {
                return_value,
                outputs,
                ..
            } => {
                if let Some((typ, _)) = return_value {
                    collect_surface(typ, &mut raw_handles);
                }
                for output in outputs {
                    collect_surface(&output.typ, &mut raw_handles);
                }
            }
            PyReturnShape::Void => {}
        }
    }
    for constant in &apis.constants {
        if let PyConstantValue::BrandedHandle { handle_name, .. } = &constant.value {
            raw_handles.insert(handle_name.clone());
        }
    }
    for pod in apis.pod_structs.values() {
        for field in &pod.fields {
            if let PodFieldSemantics::Handle { name } = &field.semantics {
                raw_handles.insert(name.clone());
            }
        }
    }
    for builder in &apis.native_builders {
        for field in &builder.fields {
            if let NativeBuilderFieldKind::BorrowedHandle {
                handle_name: Some(name),
                ..
            } = &field.kind
            {
                raw_handles.insert(name.clone());
            }
        }
        for field in &builder.outputs {
            if let NativeOutputFieldKind::Resource {
                handle_name: Some(name),
                ..
            } = &field.kind
            {
                raw_handles.insert(name.clone());
            }
        }
    }

    // Expand every handle family so aliases like HGDIOBJ have all constituent
    // brands declared in the module.
    let mut expanded = BTreeSet::new();
    for handle in raw_handles {
        expanded.insert(handle.clone());
        if let Some(family) = handle_input_family(&handle) {
            for member in family {
                expanded.insert((*member).to_string());
            }
        }
    }
    // Never shadow a module-defined enum, struct, result dataclass, or constant.
    let mut occupied = BTreeSet::new();
    for definition in &apis.enums {
        occupied.insert(definition.name.clone());
    }
    for symbol in apis.native_layouts.keys() {
        occupied.insert(symbol.clone());
    }
    for function in &apis.functions {
        occupied.insert(function.py_name.clone());
        if let Some(alias) = &function.unicode_alias {
            occupied.insert(alias.clone());
        }
        if let PyReturnShape::Structured { class_name, .. } = &function.return_shape {
            occupied.insert(class_name.clone());
        }
    }
    for constant in &apis.constants {
        occupied.insert(constant.name.clone());
    }
    expanded.retain(|name| !occupied.contains(name));
    expanded
}

pub(crate) fn export_names(apis: &PyProjectedApis) -> Vec<String> {
    let mut result = BTreeSet::new();
    for handle in collect_handles(apis) {
        result.insert(handle);
    }
    for definition in &apis.enums {
        result.insert(definition.name.clone());
    }
    for subsystem in collect_subsystems(apis) {
        result.insert(py_subsystem_initializer_name(subsystem).to_string());
    }
    for (symbol, layout) in &apis.native_layouts {
        if let Some(builder) = find_native_builder(apis, layout) {
            if builder.emit_size_const {
                result.insert(format!("{symbol}_SIZE"));
            }
            if builder.emit_alignment_const {
                result.insert(format!("{symbol}_ALIGNMENT"));
            }
            result.insert(symbol.clone());
            result.insert(builder.factory_name.clone());
            for field in &builder.outputs {
                result.insert(field.extractor_name.clone());
            }
        } else if let Some(pod) = apis.pod_structs.get(symbol) {
            if pod.emit_size_const {
                result.insert(format!("{symbol}_SIZE"));
            }
            if pod.emit_alignment_const {
                result.insert(format!("{symbol}_ALIGNMENT"));
            }
            result.insert(symbol.clone());
            result.insert(pod.factory_name.clone());
        } else if let Some(opaque) = apis.opaque_layouts.get(symbol) {
            result.insert(symbol.clone());
            result.insert(opaque.factory_name.clone());
        }
    }
    for function in &apis.functions {
        if let PyReturnShape::Structured { class_name, .. } = &function.return_shape {
            result.insert(class_name.clone());
        }
        result.insert(function.py_name.clone());
        if let Some(alias) = &function.unicode_alias {
            result.insert(alias.clone());
        }
    }
    for function in &apis.async_functions {
        result.insert(function.py_name.clone());
    }
    result.extend(apis.enumerations.iter().map(|f| f.name.clone()));
    for constant in &apis.constants {
        result.insert(constant.name.clone());
    }
    result.into_iter().collect()
}

pub(crate) fn direct_scalar_invoke_method(function: &PyFunction) -> Option<&'static str> {
    if function.subsystem.is_some()
        || function.runtime.capture_last_error
        || function
            .runtime
            .parameters
            .iter()
            .any(|parameter| parameter.direction != Direction::In)
        || !direct_scalar_return_delivery_guaranteed(&function.runtime)
    {
        return None;
    }
    let direct_method = match function.runtime.return_abi {
        None => "invoke_void",
        Some(AbiType::U32) => "invoke_u32",
        Some(AbiType::I32) => "invoke_i32",
        Some(AbiType::Bool32) => "invoke_bool32",
        Some(AbiType::I64 | AbiType::U64 | AbiType::Handle)
            if super::super::shared::lower::simple_scalar_inputs(&function.runtime) =>
        {
            "invoke_wide_int"
        }
        _ => return None,
    };
    match &function.return_shape {
        PyReturnShape::Void => Some(direct_method),
        PyReturnShape::Direct {
            typ,
            conversion,
            may_be_unavailable,
        } => {
            if *may_be_unavailable || matches!(typ, PySurfaceType::NativeStruct(_)) {
                return None;
            }
            match (direct_method, conversion) {
                ("invoke_u32" | "invoke_i32" | "invoke_wide_int", PyConversion::ToInt) => {
                    Some(direct_method)
                }
                ("invoke_bool32", PyConversion::ToBool) => Some("invoke_bool32"),
                _ => None,
            }
        }
        PyReturnShape::Structured {
            status,
            return_value,
            return_may_be_unavailable,
            outputs,
            last_error,
            ..
        } => {
            if *return_may_be_unavailable || !outputs.is_empty() || *last_error {
                return None;
            }
            if *status {
                matches!(direct_method, "invoke_u32" | "invoke_i32").then_some(direct_method)
            } else if let Some((typ, conversion)) = return_value {
                if matches!(typ, PySurfaceType::NativeStruct(_)) {
                    return None;
                }
                match (direct_method, conversion) {
                    ("invoke_u32" | "invoke_i32" | "invoke_wide_int", PyConversion::ToInt) => {
                        Some(direct_method)
                    }
                    ("invoke_bool32", PyConversion::ToBool) => Some("invoke_bool32"),
                    _ => None,
                }
            } else {
                None
            }
        }
    }
}

pub(crate) fn render_py(apis: &PyProjectedApis) -> String {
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

    let needs_struct_pack = apis.functions.iter().any(|f| {
        f.inputs
            .iter()
            .any(|i| matches!(i, PyInputExpression::ScalarPointer { .. }))
    });
    let needs_u32_flags = apis.functions.iter().any(|f| {
        f.inputs.iter().any(|i| {
            matches!(
                i,
                PyInputExpression::Surface {
                    conversion: PyConversion::U32Flags,
                    ..
                }
            )
        })
    }) || apis.pod_structs.values().any(|pod| {
        pod.fields.iter().any(|field| {
            !field.readonly
                && field.count == 1
                && matches!(
                    field.semantics,
                    PodFieldSemantics::Enum {
                        is_flags: true,
                        is_64bit: false,
                        ..
                    }
                )
                && matches!(field.typ, NativeFieldType::Scalar(NativeScalar::U32))
        })
    });
    let needs_dataclass = apis
        .functions
        .iter()
        .any(|f| matches!(f.return_shape, PyReturnShape::Structured { .. }));
    let has_flags_enum = apis.enums.iter().any(|e| e.is_flags);
    let has_plain_enum = apis.enums.iter().any(|e| !e.is_flags);
    let needs_to_enum = apis.functions.iter().any(|f| match &f.return_shape {
        PyReturnShape::Direct {
            typ: PySurfaceType::Enum(_),
            ..
        } => true,
        PyReturnShape::Structured {
            return_value,
            outputs,
            ..
        } => {
            matches!(return_value, Some((PySurfaceType::Enum(_), _)))
                || outputs
                    .iter()
                    .any(|o| matches!(o.typ, PySurfaceType::Enum(_)))
        }
        PyReturnShape::Void | PyReturnShape::Direct { .. } => false,
    }) || apis.pod_structs.values().any(|pod| {
        pod.fields
            .iter()
            .any(|field| matches!(field.semantics, PodFieldSemantics::Enum { .. }))
    });
    let needs_arch = apis.native_layouts.iter().any(|(symbol, layout)| {
        let arch_diff = !(layout.x86.size == layout.x64.size
            && layout.x64.size == layout.arm64.size
            && layout.x86.alignment == layout.x64.alignment
            && layout.x64.alignment == layout.arm64.alignment);
        if !arch_diff {
            return false;
        }
        apis.pod_structs.contains_key(symbol)
            || find_native_builder(apis, layout)
                .is_some_and(|b| b.emit_size_const || b.emit_alignment_const)
    });
    let needs_pod = !apis.pod_structs.is_empty();
    let needs_unset = apis
        .pod_structs
        .values()
        .any(|pod| pod.fields.iter().any(|f| !f.readonly));

    // Render body first so the import header includes ONLY referenced symbols
    // (zero `reportUnusedImport` diagnostics under strict Pyright).
    let mut body = String::new();

    if needs_arch {
        body.push_str("_ARCH: _dw_Final[str] = _host_architecture()\n");
    }
    if needs_unset {
        body.push_str("_UNSET: _dw_Final[object] = object()\n");
    }
    if needs_arch || needs_unset {
        body.push('\n');
    }

    // Namespace-local handle brands
    if !local_handles.is_empty() {
        for handle in &local_handles {
            body.push_str(&format!("{handle} = _dw_NewType({handle:?}, int)\n"));
        }
        body.push('\n');
    }

    // Internal helpers (only emitted when needed)
    if apis
        .functions
        .iter()
        .any(|f| direct_scalar_invoke_method(f) == Some("invoke_wide_int"))
    {
        body.push_str(
            "if hasattr(_DynWin32Function, 'invoke_wide_int'):\n\
             \x20   _invoke_wide_int = _DynWin32Function.invoke_wide_int\n\
             else:\n\
             \x20   def _invoke_wide_int(self: _DynWin32Function, args: _dw_Sequence[_DynWin32Value] | None = None) -> int:\n\
             \x20       value = self.invoke(args).return_value\n\
             \x20       assert value is not None\n\
             \x20       return _DynWin32.to_int(value)\n\n\n",
        );
    }
    if needs_pod {
        body.push_str(
            "def _is_native_struct(value: object) -> _dw_TypeGuard[_DynWin32NativeStruct[_dw_Any]]:\n\
             \x20   return isinstance(value, _DynWin32NativeStruct)\n\n\n\
             def _unwrap_native_struct(value: object) -> _DynWin32NativeStruct[_dw_Any]:\n\
             \x20   if _is_native_struct(value):\n\
             \x20       return value\n\
             \x20   inner = getattr(value, \"_struct\", None)\n\
             \x20   if _is_native_struct(inner):\n\
             \x20       return inner\n\
             \x20   raise TypeError(f\"Expected DynWin32NativeStruct or POD wrapper, not {type(value).__name__}\")\n\n\n",
        );
    }
    if needs_to_enum {
        body.push_str(
            "def _to_enum(enum_cls: _dw_Any, value: int) -> _dw_Any:\n\
             \x20   try:\n\
             \x20       return enum_cls(value)\n\
             \x20   except ValueError:\n\
             \x20       return value\n\n\n",
        );
    }
    if needs_u32_flags {
        body.push_str(
            "def _u32_flags_int(value: _dw_Any) -> int:\n\
             \x20   if isinstance(value, bool):\n\
             \x20       raise ValueError(\"flags must be a native 32-bit integer or bitwise combination\")\n\
             \x20   try:\n\
             \x20       normalized = int.__int__(value) if isinstance(value, int) else int.__int__(_dw_operator.index(value))\n\
             \x20   except TypeError as exc:\n\
             \x20       raise ValueError(\"flags must be a native 32-bit integer or bitwise combination\") from exc\n\
             \x20   if normalized < -0x80000000 or normalized > 0xFFFFFFFF:\n\
             \x20       raise ValueError(\"flags must be a native 32-bit integer or bitwise combination\")\n\
             \x20   return normalized & 0xFFFFFFFF\n\n\n\
             def _u32_flags(value: _dw_Any) -> _DynWin32Value:\n\
             \x20   return _DynWin32.u32(_u32_flags_int(value))\n\n\n",
        );
    }
    if needs_struct_pack {
        body.push_str(
            "def _scalar_pointer(kind: str, value: _dw_Any) -> bytes:\n\
             \x20   if kind == \"bool8\":\n\
             \x20       if not isinstance(value, bool):\n\
             \x20           raise TypeError(\"bool8 scalar pointer requires bool\")\n\
             \x20       return b\"\\x01\" if value else b\"\\x00\"\n\
             \x20   if kind == \"bool32\":\n\
             \x20       if not isinstance(value, bool):\n\
             \x20           raise TypeError(\"bool32 scalar pointer requires bool\")\n\
             \x20       return _dw_struct.pack(\"<i\", 1 if value else 0)\n\
             \x20   if kind == \"f32\":\n\
             \x20       if isinstance(value, bool) or not isinstance(value, (int, float)):\n\
             \x20           raise TypeError(\"f32 scalar pointer requires float or int\")\n\
             \x20       return _dw_struct.pack(\"<f\", float(value))\n\
             \x20   if kind == \"f64\":\n\
             \x20       if isinstance(value, bool) or not isinstance(value, (int, float)):\n\
             \x20           raise TypeError(\"f64 scalar pointer requires float or int\")\n\
             \x20       return _dw_struct.pack(\"<d\", float(value))\n\
             \x20   if isinstance(value, bool) or not isinstance(value, int):\n\
             \x20       raise TypeError(f\"{kind} scalar pointer requires int, not {type(value).__name__}\")\n\
             \x20   _fmts = {\"i8\": \"<b\", \"u8\": \"<B\", \"i16\": \"<h\", \"u16\": \"<H\", \"i32\": \"<i\", \"u32\": \"<I\", \"i64\": \"<q\", \"u64\": \"<Q\"}\n\
             \x20   fmt = _fmts.get(kind)\n\
             \x20   if fmt is None:\n\
             \x20       raise TypeError(f\"unsupported scalar pointer kind {kind}\")\n\
             \x20   try:\n\
             \x20       return _dw_struct.pack(fmt, value)\n\
             \x20   except _dw_struct.error as err:\n\
             \x20       raise OverflowError(str(err)) from err\n\n\n",
        );
    }

    // Subsystem initializers
    for subsystem in &subsystems {
        let init_name = py_subsystem_initializer_name(*subsystem);
        let runtime_method = match subsystem {
            Subsystem::Winsock => "initialize_winsock",
            Subsystem::GdiPlus => "initialize_gdi_plus",
            Subsystem::MediaFoundation => "initialize_media_foundation",
        };
        body.push_str(&format!(
            "def {init_name}() -> _DynWin32SubsystemContext:\n    return _DynWin32.{runtime_method}()\n\n\n"
        ));
    }

    // Enums
    for definition in &apis.enums {
        render_enum_py(&mut body, definition);
    }

    // Hoisted native layout descriptors, POD classes, builders, and opaque factories
    for (symbol, layout) in &apis.native_layouts {
        let descriptor = py_string_literal(&native_layout_descriptor_json(layout));
        body.push_str(&format!(
            "_NATIVE_LAYOUT_{symbol}: _dw_Final[str] = {descriptor}\n"
        ));
        if let Some(builder) = find_native_builder(apis, layout) {
            if builder.emit_size_const {
                body.push_str(&format!(
                    "{symbol}_SIZE: _dw_Final[int] = {}\n",
                    arch_metric_py(layout.x86.size, layout.x64.size, layout.arm64.size)
                ));
            }
            if builder.emit_alignment_const {
                body.push_str(&format!(
                    "{symbol}_ALIGNMENT: _dw_Final[int] = {}\n",
                    arch_metric_py(
                        layout.x86.alignment,
                        layout.x64.alignment,
                        layout.arm64.alignment
                    )
                ));
            }
            body.push_str(&format!("{symbol} = _DynWin32NativeStruct\n\n\n"));
            render_native_builder_py(&mut body, symbol, builder);
        } else if let Some(pod) = apis.pod_structs.get(symbol) {
            render_pod_struct_py(&mut body, symbol, layout, pod);
        } else if let Some(opaque) = apis.opaque_layouts.get(symbol) {
            render_opaque_layout_py(&mut body, opaque);
        }
    }

    // Constants
    if !apis.constants.is_empty() {
        for constant in &apis.constants {
            let expr = render_constant_py(&constant.value);
            body.push_str(&format!("{} = {expr}\n", constant.name));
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
            body.push_str(&format!(
                "@_dw_dataclass(frozen=True, slots=True)\nclass {class_name}:\n"
            ));
            let mut has_fields = false;
            if *status {
                let opt = if *return_may_be_unavailable {
                    " | None"
                } else {
                    ""
                };
                body.push_str(&format!("    status: int{opt}\n"));
                has_fields = true;
            } else if return_value.is_some() {
                body.push_str("    result: _dw_Any\n");
                has_fields = true;
            }
            for output in outputs {
                body.push_str(&format!("    {}: _dw_Any\n", output.name));
                has_fields = true;
            }
            if *last_error {
                body.push_str("    last_error: int\n");
                has_fields = true;
            }
            if !has_fields {
                body.push_str("    pass\n");
            }
            body.push_str("\n\n");
        }
    }

    // Functions
    if apis
        .functions
        .iter()
        .any(|f| !f.runtime.parameters.is_empty())
    {
        body.push_str(
            "def _p(abi: str, direction: str = \"in\", **options: object) -> dict[str, object]:\n\
             \x20   return {\"type\": abi, \"direction\": direction, **options}\n\n\n",
        );
    }
    let contracts = contract_ids(apis.functions.iter().map(|f| &f.runtime), |id, json| {
        body.push_str(&format!("_CC{id} = {}\n", py_string_literal(json)));
    });
    for (function, contract) in apis.functions.iter().zip(contracts) {
        render_function_py(&mut body, function, &symbols, &apis.pod_structs, contract);
    }

    for f in &apis.enumerations {
        let name = &f.name;
        let signature = enumeration_signature(f, &symbols);
        body.push_str(&format!("def {name}{signature}:\n"));
        let args = match f.kind {
            EnumerationKind::Windows => "",
            EnumerationKind::ChildWindows => "parent",
            EnumerationKind::ThreadWindows => "thread_id",
            EnumerationKind::DisplayMonitors => {
                let layout = f.rect.as_ref().expect("validated monitor RECT");
                let rect = &symbols[&(layout.namespace.clone(), layout.name.clone())];
                body.push_str(&format!(
                    "    bounds = None if clip is None else (clip.left, clip.top, clip.right, clip.bottom)\n    return [(monitor, {rect}(left=l, top=t, right=r, bottom=b))\n            for monitor, (l, t, r, b) in _DynWin32.enum_display_monitors(hdc, bounds)]\n\n\n"
                ));
                continue;
            }
        };
        body.push_str(&format!("    return _DynWin32.{name}({args})\n\n\n"));
    }

    // Async I/O functions
    for function in &apis.async_functions {
        render_async_function_py(&mut body, function);
    }

    // __all__
    let exports = export_names(apis);
    body.push_str("__all__ = [\n");
    for name in &exports {
        body.push_str(&format!("    {name:?},\n"));
    }
    body.push_str("]\n");

    // Assemble exact header imports from body usage.
    let mut out = String::with_capacity(body.len() + 512);
    out.push_str("# Generated by dynwinrt-codegen — do not edit\n");
    out.push_str("from __future__ import annotations\n\n");

    if needs_u32_flags {
        out.push_str("import operator as _dw_operator\n");
    }
    if needs_struct_pack {
        out.push_str("import struct as _dw_struct\n");
    }
    if needs_dataclass {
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
    if !apis.functions.is_empty() {
        out.push_str("from functools import cache as _dw_cache\n");
    }
    let mut typing_items = Vec::new();
    for (needle, spec) in [
        ("_dw_Any", "Any as _dw_Any"),
        ("_dw_Final", "Final as _dw_Final"),
        ("_dw_NewType", "NewType as _dw_NewType"),
        ("_dw_Self", "Self as _dw_Self"),
        ("_dw_Sequence", "Sequence as _dw_Sequence"),
        ("_dw_SupportsIndex", "SupportsIndex as _dw_SupportsIndex"),
        ("_dw_TypeGuard", "TypeGuard as _dw_TypeGuard"),
        ("_dw_cast", "cast as _dw_cast"),
    ] {
        if body.contains(needle) {
            typing_items.push(spec);
        }
    }
    if !typing_items.is_empty() {
        out.push_str(&format!("from typing import {}\n", typing_items.join(", ")));
    }
    out.push('\n');

    // Safe runtime imports (Layers 1 & 2 ONLY — never dynwinrt.win32.unsafe)
    let mut win32_imports = Vec::new();
    for (needle, spec) in [
        ("_DynWin32.", "DynWin32 as _DynWin32"),
        (
            "_DynWin32NativeStruct",
            "DynWin32NativeStruct as _DynWin32NativeStruct",
        ),
        ("_DynWin32Resource", "DynWin32Resource as _DynWin32Resource"),
        (
            "_DynWin32SubsystemContext",
            "DynWin32SubsystemContext as _DynWin32SubsystemContext",
        ),
        ("_DynWin32Value", "DynWin32Value as _DynWin32Value"),
    ] {
        if body.contains(needle) {
            win32_imports.push(spec.to_string());
        }
    }
    for handle in &shared_handles {
        win32_imports.push(format!("{handle} as {handle}"));
    }
    if !win32_imports.is_empty() {
        out.push_str(&format!(
            "from dynwinrt.win32 import (\n    {},\n)\n",
            win32_imports.join(",\n    ")
        ));
    }

    let mut abi_imports = Vec::new();
    for (needle, spec) in [
        ("_DynWin32Function", "DynWin32Function as _DynWin32Function"),
        (
            "_assert_native_struct_layout",
            "assert_native_struct_layout as _assert_native_struct_layout",
        ),
        (
            "_host_architecture",
            "host_architecture as _host_architecture",
        ),
        ("_native_struct(", "native_struct as _native_struct"),
        (
            "_native_struct_value(",
            "native_struct_value as _native_struct_value",
        ),
        (
            "_to_native_struct(",
            "to_native_struct as _to_native_struct",
        ),
    ] {
        if body.contains(needle) {
            abi_imports.push(spec);
        }
    }
    if !abi_imports.is_empty() {
        out.push_str(&format!(
            "from dynwinrt.win32.abi import (\n    {},\n)\n",
            abi_imports.join(",\n    ")
        ));
    }
    out.push('\n');
    out.push_str(&body);
    out
}

fn arch_metric_py(x86: usize, x64: usize, arm64: usize) -> String {
    if x86 == x64 && x64 == arm64 {
        x64.to_string()
    } else if x64 == arm64 {
        format!("({x86} if _ARCH == \"x86\" else {x64})")
    } else {
        format!("({x86} if _ARCH == \"x86\" else ({arm64} if _ARCH == \"arm64\" else {x64}))")
    }
}

fn render_constant_py(value: &PyConstantValue) -> String {
    match value {
        PyConstantValue::Bool(v) => {
            if *v {
                "True".into()
            } else {
                "False".into()
            }
        }
        PyConstantValue::Int(v) | PyConstantValue::BrandedHandle { value: v, .. } => v.to_string(),
        PyConstantValue::Float32Bits(bits) => format_py_float(f64::from(f32::from_bits(*bits))),
        PyConstantValue::Float64Bits(bits) => format_py_float(f64::from_bits(*bits)),
        PyConstantValue::String(s) => py_string_literal(s),
    }
}

fn format_py_float(v: f64) -> String {
    if v.is_nan() {
        "float(\"nan\")".into()
    } else if v.is_infinite() {
        if v.is_sign_negative() {
            "float(\"-inf\")".into()
        } else {
            "float(\"inf\")".into()
        }
    } else {
        format!("{v:?}")
    }
}

fn render_enum_py(out: &mut String, definition: &EnumDefinition) {
    if definition.is_flags {
        out.push_str(&format!(
            "class {}(_dw_IntFlag, boundary=_dw_KEEP):\n",
            definition.name
        ));
    } else {
        out.push_str(&format!("class {}(_dw_IntEnum):\n", definition.name));
    }
    if definition.members.is_empty() {
        out.push_str("    pass\n\n\n");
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
    out.push_str("\n\n");
}

fn pod_field_key_py(key: &PodFieldKey) -> String {
    match key {
        PodFieldKey::Index(index) => index.to_string(),
        PodFieldKey::Name(name) => py_string_literal(name),
    }
}

fn render_pod_struct_py(out: &mut String, symbol: &str, layout: &NativeLayout, pod: &PyPodStruct) {
    let size_expr = arch_metric_py(layout.x86.size, layout.x64.size, layout.arm64.size);
    let align_expr = arch_metric_py(
        layout.x86.alignment,
        layout.x64.alignment,
        layout.arm64.alignment,
    );
    if pod.emit_size_const {
        out.push_str(&format!("{symbol}_SIZE: _dw_Final[int] = {size_expr}\n"));
    }
    if pod.emit_alignment_const {
        out.push_str(&format!(
            "{symbol}_ALIGNMENT: _dw_Final[int] = {align_expr}\n"
        ));
    }

    let layout_var = format!("_NATIVE_LAYOUT_{symbol}");
    let mut init_params = Vec::new();
    let mut init_assigns = String::new();
    let mut props = String::new();

    for field in &pod.fields {
        let prop = &field.py_name;
        let key = pod_field_key_py(&field.key);
        if field.readonly {
            props.push_str(&format!(
                "    @property\n    def {prop}(self) -> _dw_Any:\n        return self._struct.get_field({key})\n\n"
            ));
            continue;
        }
        init_params.push(format!("{prop}: _dw_Any = _UNSET"));
        init_assigns.push_str(&format!(
            "        if {prop} is not _UNSET:\n            self.{prop} = {prop}\n"
        ));
        if field.count == 1 {
            match &field.semantics {
                PodFieldSemantics::Bool8 | PodFieldSemantics::Bool32 => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> bool:\n\
                         \x20       return self._struct.get_field({key}) != 0\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       if not isinstance(value, bool):\n\
                         \x20           raise TypeError(\"{symbol}.{prop} must be a bool\")\n\
                         \x20       self._struct.set_field({key}, 1 if value else 0)\n\n"
                    ));
                }
                PodFieldSemantics::Enum {
                    name: enum_name,
                    is_flags: true,
                    is_64bit: false,
                } if matches!(field.typ, NativeFieldType::Scalar(NativeScalar::U32)) => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> {enum_name}:\n\
                         \x20       return _to_enum({enum_name}, self._struct.get_field({key}))\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, _u32_flags_int(value))\n\n"
                    ));
                }
                PodFieldSemantics::Enum {
                    name: enum_name, ..
                } => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> {enum_name}:\n\
                         \x20       return _to_enum({enum_name}, self._struct.get_field({key}))\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, value)\n\n"
                    ));
                }
                PodFieldSemantics::NestedStruct { symbol: nested } => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> {nested}:\n\
                         \x20       return {nested}.from_native(self._struct.get_nested_view({key}))\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, _unwrap_native_struct(value))\n\n"
                    ));
                }
                PodFieldSemantics::AnonymousNestedAggregate => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> _DynWin32NativeStruct[_dw_Any]:\n\
                         \x20       return self._struct.get_nested_view({key})\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, _unwrap_native_struct(value))\n\n"
                    ));
                }
                PodFieldSemantics::Scalar
                | PodFieldSemantics::Char16
                | PodFieldSemantics::Handle { .. }
                | PodFieldSemantics::Guid => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> _dw_Any:\n\
                         \x20       return self._struct.get_field({key})\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, value)\n\n"
                    ));
                }
            }
        } else {
            match &field.semantics {
                PodFieldSemantics::NestedStruct { symbol: nested } => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> tuple[{nested}, ...]:\n\
                         \x20       return tuple({nested}.from_native(_v) for _v in self._struct.get_field({key}))\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, [_unwrap_native_struct(_v) for _v in value])\n\n"
                    ));
                }
                PodFieldSemantics::Bool8 | PodFieldSemantics::Bool32 => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> tuple[bool, ...]:\n\
                         \x20       return tuple(_v != 0 for _v in self._struct.get_field({key}))\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       _items = []\n\
                         \x20       for _v in value:\n\
                         \x20           if not isinstance(_v, bool):\n\
                         \x20               raise TypeError(\"{symbol}.{prop} elements must be bool\")\n\
                         \x20           _items.append(1 if _v else 0)\n\
                         \x20       self._struct.set_field({key}, _items)\n\n"
                    ));
                }
                PodFieldSemantics::Enum {
                    name: enum_name, ..
                } => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> tuple[{enum_name}, ...]:\n\
                         \x20       return tuple(_to_enum({enum_name}, _v) for _v in self._struct.get_field({key}))\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, value)\n\n"
                    ));
                }
                PodFieldSemantics::Scalar
                | PodFieldSemantics::Char16
                | PodFieldSemantics::Handle { .. }
                | PodFieldSemantics::Guid
                | PodFieldSemantics::AnonymousNestedAggregate => {
                    props.push_str(&format!(
                        "    @property\n\
                         \x20   def {prop}(self) -> tuple[_dw_Any, ...]:\n\
                         \x20       return _dw_cast(\"tuple[_dw_Any, ...]\", self._struct.get_field({key}))\n\n\
                         \x20   @{prop}.setter\n\
                         \x20   def {prop}(self, value: _dw_Any) -> None:\n\
                         \x20       self._struct.set_field({key}, value)\n\n"
                    ));
                }
            }
            if let Some(text_prop) = &field.text_py_name {
                init_params.push(format!("{text_prop}: _dw_Any = _UNSET"));
                init_assigns.push_str(&format!(
                    "        if {text_prop} is not _UNSET:\n            self.{text_prop} = {text_prop}\n"
                ));
                props.push_str(&format!(
                    "    @property\n\
                     \x20   def {text_prop}(self) -> str:\n\
                     \x20       return self._struct.read_utf16_field({key})\n\n\
                     \x20   @{text_prop}.setter\n\
                     \x20   def {text_prop}(self, value: str) -> None:\n\
                     \x20       self._struct.write_utf16_field({key}, value)\n\n"
                ));
            }
        }
    }

    out.push_str(&format!(
        "class {symbol}:\n\
         \x20   __slots__ = (\"_struct\",)\n\
         \x20   SIZE: _dw_Final[int] = {size_expr}\n\
         \x20   ALIGNMENT: _dw_Final[int] = {align_expr}\n\
         \x20   DESCRIPTOR: _dw_Final[str] = {layout_var}\n\n"
    ));
    if init_params.is_empty() {
        out.push_str("    def __init__(self) -> None:\n");
    } else {
        out.push_str(&format!(
            "    def __init__(self, *, {}) -> None:\n",
            init_params.join(", ")
        ));
    }
    out.push_str(&format!(
        "        self._struct = _DynWin32NativeStruct({layout_var})\n"
    ));
    if let Some(size_field) = &pod.size_field {
        out.push_str(&format!(
            "        self._struct.set_field({}, self._struct.byte_size)\n",
            py_string_literal(size_field)
        ));
    }
    out.push_str(&init_assigns);
    out.push('\n');

    out.push_str(&format!(
        "    @classmethod\n\
         \x20   def zeroed(cls) -> _dw_Self:\n\
         \x20       return cls()\n\n\
         \x20   @classmethod\n\
         \x20   def from_bytes(cls, data: _dw_Any) -> _dw_Self:\n\
         \x20       return cls.from_native(_DynWin32NativeStruct({layout_var}, data))\n\n\
         \x20   @classmethod\n\
         \x20   def from_native(cls, native: _dw_Any) -> _dw_Self:\n\
         \x20       _assert_native_struct_layout(native, {layout_var})\n\
         \x20       wrapper = object.__new__(cls)\n\
         \x20       wrapper._struct = native\n\
         \x20       return wrapper\n\n\
         \x20   _from_native = from_native\n\n\
         \x20   @property\n\
         \x20   def native(self) -> _DynWin32NativeStruct[_dw_Any]:\n\
         \x20       return self._struct\n\n\
         \x20   @property\n\
         \x20   def native_struct(self) -> _DynWin32NativeStruct[_dw_Any]:\n\
         \x20       return self._struct\n\n\
         \x20   @property\n\
         \x20   def byte_size(self) -> int:\n\
         \x20       return self._struct.byte_size\n\n\
         \x20   @property\n\
         \x20   def alignment(self) -> int:\n\
         \x20       return self._struct.alignment\n\n\
         \x20   @property\n\
         \x20   def descriptor(self) -> str:\n\
         \x20       return self._struct.descriptor\n\n\
         {props}\
         \x20   def read_utf16_field(self, field: str | _dw_SupportsIndex) -> str:\n\
         \x20       return self._struct.read_utf16_field(field)\n\n\
         \x20   def write_utf16_field(self, field: str | _dw_SupportsIndex, text: str) -> None:\n\
         \x20       self._struct.write_utf16_field(field, text)\n\n\
         \x20   def read_ansi_field(self, field: str | _dw_SupportsIndex) -> str:\n\
         \x20       return self._struct.read_ansi_field(field)\n\n\
         \x20   def write_ansi_field(self, field: str | _dw_SupportsIndex, text: str) -> None:\n\
         \x20       self._struct.write_ansi_field(field, text)\n\n\
         \x20   def to_bytes(self) -> bytes:\n\
         \x20       return self._struct.to_bytes()\n\n\
         \x20   def clone(self) -> _dw_Self:\n\
         \x20       return type(self).from_native(self._struct.clone())\n\n\
         \x20   def __len__(self) -> int:\n\
         \x20       return self._struct.byte_size\n\n\
         \x20   def __enter__(self) -> _dw_Self:\n\
         \x20       self._struct.__enter__()\n\
         \x20       return self\n\n\
         \x20   def __exit__(self, exc_type: _dw_Any, exc_value: _dw_Any, traceback: _dw_Any) -> bool:\n\
         \x20       return self._struct.__exit__(exc_type, exc_value, traceback)\n\n\
         \x20   def __buffer__(self, flags: int, /) -> memoryview:\n\
         \x20       return memoryview(self._struct)\n\n\
         \x20   def __release_buffer__(self, buffer: memoryview, /) -> None:\n\
         \x20       buffer.release()\n\n\n"
    ));

    // Factory helper create_<snake_symbol>
    if init_params.is_empty() {
        out.push_str(&format!(
            "def {}(data: _dw_Any = None) -> {symbol}:\n\
             \x20   if data is None:\n\
             \x20       return {symbol}()\n\
             \x20   return {symbol}.from_bytes(data)\n\n\n",
            pod.factory_name
        ));
    } else {
        out.push_str(&format!(
            "def {}(data: _dw_Any = None, *, {}) -> {symbol}:\n\
             \x20   if data is not None:\n\
             \x20       return {symbol}.from_bytes(data)\n\
             \x20   return {symbol}({})\n\n\n",
            pod.factory_name,
            init_params.join(", "),
            pod.fields
                .iter()
                .filter(|f| !f.readonly)
                .flat_map(|f| {
                    let mut args = vec![format!("{0}={0}", f.py_name)];
                    if let Some(t) = &f.text_py_name {
                        args.push(format!("{t}={t}"));
                    }
                    args
                })
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
}

fn render_native_builder_py(out: &mut String, layout_symbol: &str, builder: &PyNativeBuilder) {
    let layout_var = format!("_NATIVE_LAYOUT_{layout_symbol}");
    let params = builder
        .fields
        .iter()
        .map(|field| {
            let default = match &field.kind {
                NativeBuilderFieldKind::Boolean if field.optional => " = False",
                _ if field.optional => " = None",
                _ => "",
            };
            format!("{}: _dw_Any{default}", field.py_name)
        })
        .collect::<Vec<_>>();
    if params.is_empty() {
        out.push_str(&format!(
            "def {}() -> _DynWin32NativeStruct[_dw_Any]:\n",
            builder.factory_name
        ));
    } else {
        out.push_str(&format!(
            "def {}(*, {}) -> _DynWin32NativeStruct[_dw_Any]:\n",
            builder.factory_name,
            params.join(", ")
        ));
    }
    out.push_str(&format!(
        "    _value = _DynWin32NativeStruct({layout_var})\n"
    ));
    if let Some(size_field) = &builder.size_field {
        out.push_str(&format!(
            "    _value.set_field({}, _value.byte_size)\n",
            py_string_literal(size_field)
        ));
    }
    for (field_idx, field) in builder.fields.iter().enumerate() {
        let local = &field.py_name;
        let native_lit = py_string_literal(&field.native_name);
        let norm_var = format!("_norm_{field_idx}");
        match &field.kind {
            NativeBuilderFieldKind::InlineUtf16 => out.push_str(&format!(
                "    if {local} is not None:\n        _value.write_utf16_field({native_lit}, {local})\n"
            )),
            NativeBuilderFieldKind::Guid => out.push_str(&format!(
                "    if {local} is not None:\n        _value.set_field({native_lit}, {local})\n"
            )),
            NativeBuilderFieldKind::Boolean => {
                out.push_str(&format!(
                    "    _value.set_bool32_field({native_lit}, {local})\n"
                ));
            }
            NativeBuilderFieldKind::U16 { .. }
            | NativeBuilderFieldKind::I32 { .. }
            | NativeBuilderFieldKind::U32 { allowed_bits: None, .. } => {
                out.push_str(&format!(
                    "    if {local} is not None:\n\
                     \x20       if isinstance({local}, bool) or not isinstance({local}, int):\n\
                     \x20           raise TypeError(\"{0}.{1} must be an int\")\n\
                     \x20       {norm_var} = int.__int__({local})\n\
                     \x20       _value.set_field({native_lit}, {norm_var})\n",
                    builder.canonical_name, field.py_name
                ));
            }
            NativeBuilderFieldKind::U32 {
                allowed_bits: Some(allowed),
                ..
            } => {
                out.push_str(&format!(
                    "    if {local} is not None:\n\
                     \x20       if isinstance({local}, bool) or not isinstance({local}, int):\n\
                     \x20           raise TypeError(\"{0}.{1} must be an int\")\n\
                     \x20       {norm_var} = int.__int__({local})\n\
                     \x20       if {norm_var} < 0 or {norm_var} > 0xFFFFFFFF:\n\
                     \x20           raise ValueError(\"{0}.{1} must be an unsigned 32-bit integer\")\n\
                     \x20       if ({norm_var} & (~{2:#010x} & 0xFFFFFFFF)) != 0:\n\
                     \x20           raise ValueError(\"{0}.{1} contains unsupported flag bits outside {2:#010x}\")\n\
                     \x20       _value.set_field({native_lit}, {norm_var})\n",
                    builder.canonical_name, field.py_name, allowed
                ));
            }
            NativeBuilderFieldKind::DataPointer { nullable } => {
                let py_null = py_bool(*nullable);
                out.push_str(&format!(
                    "    _value.set_pointer_field({native_lit}, _DynWin32.data_pointer({local}, {py_null}))\n"
                ));
            }
            NativeBuilderFieldKind::String { encoding, nullable } => {
                let helper = match encoding {
                    StringEncoding::Wide => "wide_string",
                    StringEncoding::Ansi => "ansi_string",
                };
                let py_null = py_bool(*nullable);
                if field.optional {
                    out.push_str(&format!(
                        "    if {local} is not None:\n        _value.set_pointer_field({native_lit}, _DynWin32.{helper}({local}, {py_null}))\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "    _value.set_pointer_field({native_lit}, _DynWin32.{helper}({local}, {py_null}))\n"
                    ));
                }
            }
            NativeBuilderFieldKind::CountedBuffer {
                length_field,
                nullable,
            } => {
                let len_lit = py_string_literal(length_field);
                let py_null = py_bool(*nullable);
                if field.optional {
                    out.push_str(&format!(
                        "    if {local} is not None:\n        _value.set_counted_buffer_field({native_lit}, {len_lit}, {local}, {py_null})\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "    _value.set_counted_buffer_field({native_lit}, {len_lit}, {local}, {py_null})\n"
                    ));
                }
            }
            NativeBuilderFieldKind::BorrowedHandle {
                cleanup, nullable, ..
            } => {
                let cleanup_arg = if *cleanup == Cleanup::None {
                    "None".to_string()
                } else {
                    py_string_literal(cleanup_name(*cleanup))
                };
                let py_null = py_bool(*nullable);
                let guard = if field.optional { format!("if {local} is not None:\n        ") } else { String::new() };
                out.push_str(&format!(
                    "    {guard}_value.set_handle_field({native_lit}, {local}, {cleanup_arg}, {py_null})\n"
                ));
            }
        }
    }
    out.push_str("    return _value\n\n\n");

    for field in &builder.outputs {
        let native_lit = py_string_literal(&field.native_name);
        match &field.kind {
            NativeOutputFieldKind::U32 => {
                out.push_str(&format!(
                    "def {}(value: _DynWin32NativeStruct[_dw_Any]) -> int:\n\
                     \x20   _assert_native_struct_layout(value, {layout_var})\n\
                     \x20   return value.get_result_u32({native_lit})\n\n\n",
                    field.extractor_name
                ));
            }
            NativeOutputFieldKind::Resource { cleanup, .. } => {
                let cleanup_lit = py_string_literal(cleanup_name(*cleanup));
                out.push_str(&format!(
                    "def {}(value: _DynWin32NativeStruct[_dw_Any]) -> _DynWin32Resource[_dw_Any] | None:\n\
                     \x20   _assert_native_struct_layout(value, {layout_var})\n\
                     \x20   return value.take_result_resource({native_lit}, {cleanup_lit})\n\n\n",
                    field.extractor_name
                ));
            }
            NativeOutputFieldKind::OwnedBytes {
                length_field,
                cleanup,
            } => {
                let len_lit = py_string_literal(length_field);
                let cleanup_lit = py_string_literal(cleanup_name(*cleanup));
                out.push_str(&format!(
                    "def {}(value: _DynWin32NativeStruct[_dw_Any]) -> bytes | None:\n\
                     \x20   _assert_native_struct_layout(value, {layout_var})\n\
                     \x20   return value.take_result_bytes({native_lit}, {len_lit}, {cleanup_lit})\n\n\n",
                    field.extractor_name
                ));
            }
        }
    }
}

fn render_opaque_layout_py(out: &mut String, opaque: &PyOpaqueLayout) {
    let symbol = &opaque.symbol;
    let layout_var = format!("_NATIVE_LAYOUT_{symbol}");
    out.push_str(&format!("{symbol} = _DynWin32NativeStruct\n\n\n"));
    if opaque.contains_pointers {
        out.push_str(&format!(
            "def {}() -> _DynWin32NativeStruct[_dw_Any]:\n\
             \x20   return _DynWin32NativeStruct({layout_var})\n\n\n",
            opaque.factory_name
        ));
    } else {
        out.push_str(&format!(
            "def {}(data: _dw_Any = None) -> _DynWin32NativeStruct[_dw_Any]:\n\
             \x20   return _DynWin32NativeStruct({layout_var}, data)\n\n\n",
            opaque.factory_name
        ));
    }
}

fn render_runtime_plan_py(
    out: &mut String,
    runtime: &RuntimePlan,
    symbols: &BTreeMap<(String, String), String>,
    contract: usize,
    bind_fn: &str,
) {
    out.push_str(&format!(
        "\n\n@_dw_cache\n\
         def {bind_fn}() -> _DynWin32Function:\n\
         \x20   return _DynWin32Function.bind({{\n\
         \x20       \"dll\": {}, \"entry_point\": {},\n\
         \x20       \"parameters\": [",
        py_string_literal(&runtime.dll),
        py_string_literal(&runtime.entry_point),
    ));
    let symbol = |layout: &NativeLayout| &symbols[&(layout.namespace.clone(), layout.name.clone())];
    for (index, parameter) in runtime.parameters.iter().enumerate() {
        if index != 0 {
            out.push_str(", ");
        }
        out.push_str(&format!(
            "_p({}",
            py_string_literal(abi_name(parameter.abi))
        ));
        if parameter.direction != Direction::In {
            out.push_str(&format!(
                ", {}",
                py_string_literal(direction_name(parameter.direction))
            ));
        }
        if parameter.nullable {
            out.push_str(", nullable=True");
        }
        if parameter.cleanup != Cleanup::None {
            out.push_str(&format!(
                ", cleanup={}",
                py_string_literal(cleanup_name(parameter.cleanup))
            ));
        }
        if parameter.consumes_resource {
            out.push_str(", consumes_resource=True");
        }
        if parameter.resource_cleanup != Cleanup::None {
            out.push_str(&format!(
                ", resource_cleanup={}",
                py_string_literal(cleanup_name(parameter.resource_cleanup))
            ));
        }
        if let Some(layout) = &parameter.aggregate {
            out.push_str(&format!(
                ", aggregate_descriptor=_NATIVE_LAYOUT_{}",
                symbol(layout)
            ));
        }
        if let Some(layout) = &parameter.pointee_aggregate {
            out.push_str(&format!(
                ", pointee_descriptor=_NATIVE_LAYOUT_{}",
                symbol(layout)
            ));
        }
        out.push(')');
    }
    out.push_str("],\n");
    if let Some(abi) = runtime.return_abi {
        out.push_str(&format!(
            "        \"return_type\": {},\n",
            py_string_literal(abi_name(abi))
        ));
    }
    if runtime.return_cleanup != Cleanup::None {
        out.push_str(&format!(
            "        \"return_cleanup\": {},\n",
            py_string_literal(cleanup_name(runtime.return_cleanup))
        ));
    }
    if runtime.success_rule != SuccessRule::Always {
        out.push_str(&format!(
            "        \"success_rule\": {},\n",
            py_string_literal(success_name(runtime.success_rule))
        ));
    }
    if runtime.capture_last_error {
        out.push_str("        \"capture_last_error\": True,\n");
    }
    if runtime.calling_convention != CallingConvention::System {
        out.push_str(&format!(
            "        \"calling_convention\": {},\n",
            py_string_literal(calling_convention_name(runtime.calling_convention))
        ));
    }
    if let Some(layout) = &runtime.return_aggregate {
        out.push_str(&format!(
            "        \"return_aggregate_descriptor\": _NATIVE_LAYOUT_{},\n",
            symbol(layout)
        ));
    }
    out.push_str(&format!(
        "        \"call_contract_descriptor\": _CC{contract},\n    }})\n\n\n"
    ));
}

fn render_function_py(
    out: &mut String,
    function: &PyFunction,
    symbols: &BTreeMap<(String, String), String>,
    pod_structs: &BTreeMap<String, PyPodStruct>,
    contract: usize,
) {
    let bind_fn = format!("_bind_{}_plan", function.metadata_name);
    render_runtime_plan_py(out, &function.runtime, symbols, contract, &bind_fn);

    let mut params = function
        .parameters
        .iter()
        .map(|p| format!("{}: _dw_Any", p.name))
        .collect::<Vec<_>>();
    if function.subsystem.is_some() {
        params.insert(0, "subsystem: _DynWin32SubsystemContext".into());
    }
    out.push_str(&format!(
        "def {}({}) -> _dw_Any:\n",
        function.py_name,
        params.join(", ")
    ));
    let mut counted_buffers = BTreeMap::<usize, BTreeSet<usize>>::new();
    for input in &function.inputs {
        if let PyInputExpression::BufferLength {
            parameter_index,
            divisor,
            ..
        } = input
        {
            counted_buffers
                .entry(*parameter_index)
                .or_default()
                .insert(*divisor);
        }
    }
    for (index, parameter) in function.parameters.iter().enumerate() {
        if counted_buffers.contains_key(&index) || parameter.minimum_bytes.is_some() {
            debug_assert!(
                function.inputs.iter().any(|input| matches!(
                    input,
                    PyInputExpression::Surface {
                        parameter_index,
                        conversion: PyConversion::DataPointer | PyConversion::WritableDataPointer,
                    } if *parameter_index == index
                )),
                "counted or fixed-minimum buffer parameter `{}` in `{}` must lower via DataPointer or WritableDataPointer",
                parameter.name,
                function.metadata_name,
            );
        }
    }
    for (&parameter_index, divisors) in &counted_buffers {
        let parameter = &function.parameters[parameter_index];
        let len_var = format!("_buf_len_{parameter_index}");
        out.push_str(&format!(
            "    {len_var} = 0 if {} is None else _DynWin32.buffer_length({})\n",
            parameter.name, parameter.name
        ));
        if let Some(minimum) = parameter.minimum_bytes {
            let msg = py_string_literal(&format!(
                "{} must contain at least {minimum} bytes for its native fixed-size contract",
                parameter.name
            ));
            out.push_str(&format!(
                "    if {} is not None and {len_var} < {minimum}:\n        raise ValueError({msg})\n",
                parameter.name
            ));
        }
        for &divisor in divisors {
            if divisor > 1 {
                out.push_str(&format!(
                    "    if {len_var} % {divisor} != 0:\n        raise ValueError(\"buffer byte length is not divisible by its native element size\")\n"
                ));
            }
        }
    }
    let arguments = function
        .inputs
        .iter()
        .map(|input| render_input_py(input, function, symbols, pod_structs, &counted_buffers))
        .collect::<Vec<_>>()
        .join(", ");
    let plan_expr = format!("{bind_fn}()");
    let return_layout_symbol = function
        .runtime
        .return_aggregate
        .as_ref()
        .and_then(|layout| symbols.get(&(layout.namespace.clone(), layout.name.clone())))
        .map(String::as_str);

    if let Some(direct_method) = direct_scalar_invoke_method(function) {
        let direct_call = if direct_method == "invoke_wide_int" {
            format!("_invoke_wide_int({plan_expr}, [{arguments}])")
        } else {
            format!("{plan_expr}.{direct_method}([{arguments}])")
        };
        match &function.return_shape {
            PyReturnShape::Void => {
                out.push_str(&format!("    {direct_call}\n    return None\n\n\n"));
            }
            PyReturnShape::Direct { typ, .. } => {
                let expr = match typ {
                    PySurfaceType::Enum(enum_name) => {
                        format!("_to_enum({enum_name}, {direct_call})")
                    }
                    _ => direct_call,
                };
                out.push_str(&format!("    return {expr}\n\n\n"));
            }
            PyReturnShape::Structured {
                class_name,
                status,
                return_value,
                ..
            } => {
                if *status {
                    out.push_str(&format!(
                        "    return {class_name}(status={direct_call})\n\n\n"
                    ));
                } else {
                    let expr = match return_value {
                        Some((PySurfaceType::Enum(enum_name), _)) => {
                            format!("_to_enum({enum_name}, {direct_call})")
                        }
                        _ => direct_call,
                    };
                    out.push_str(&format!("    return {class_name}(result={expr})\n\n\n"));
                }
            }
        }
    } else {
        let invocation = function.subsystem.map_or_else(
            || format!("{plan_expr}.invoke([{arguments}])"),
            |subsystem| {
                format!(
                    "{plan_expr}.invoke_with_subsystem(subsystem, {}, [{arguments}])",
                    py_string_literal(subsystem_name(subsystem))
                )
            },
        );
        out.push_str(&format!(
            "    _call = {invocation}\n    _return = _call.return_value\n    _outputs = _call.outputs\n"
        ));
        match &function.return_shape {
            PyReturnShape::Void => {
                out.push_str("    return None\n\n\n");
            }
            PyReturnShape::Direct {
                typ,
                conversion,
                may_be_unavailable,
            } => {
                if !*may_be_unavailable {
                    out.push_str("    assert _return is not None\n");
                }
                out.push_str(&format!(
                    "    return {}\n\n\n",
                    render_result_conversion_py(
                        typ,
                        *conversion,
                        "_return",
                        *may_be_unavailable,
                        true,
                        return_layout_symbol,
                        pod_structs,
                    )
                ));
            }
            PyReturnShape::Structured {
                class_name,
                status,
                return_value,
                return_may_be_unavailable,
                outputs,
                last_error,
            } => {
                if (*status || return_value.is_some()) && !*return_may_be_unavailable {
                    out.push_str("    assert _return is not None\n");
                }
                let mut field_assigns = Vec::new();
                if *status {
                    field_assigns.push(format!(
                        "status={}",
                        render_optional_conversion_py(
                            "_return",
                            "_DynWin32.to_int(_return)".into(),
                            *return_may_be_unavailable,
                            true,
                        )
                    ));
                } else if let Some((typ, conversion)) = return_value {
                    field_assigns.push(format!(
                        "result={}",
                        render_result_conversion_py(
                            typ,
                            *conversion,
                            "_return",
                            *return_may_be_unavailable,
                            true,
                            return_layout_symbol,
                            pod_structs,
                        )
                    ));
                }
                for output in outputs {
                    let slot = format!("_outputs[{}]", output.output_index);
                    let converted = render_result_conversion_py(
                        &output.typ,
                        output.conversion,
                        &slot,
                        output.may_be_unavailable,
                        false,
                        None,
                        pod_structs,
                    );
                    field_assigns.push(format!("{}={converted}", output.name));
                }
                if *last_error {
                    out.push_str("    assert _call.last_error is not None\n");
                    field_assigns.push("last_error=_call.last_error".into());
                }
                out.push_str(&format!(
                    "    return {class_name}(\n        {},\n    )\n\n\n",
                    field_assigns.join(",\n        ")
                ));
            }
        }
    }

    if let Some(alias) = &function.unicode_alias {
        out.push_str(&format!("{alias} = {}\n\n\n", function.py_name));
    }
}

fn render_optional_conversion_py(
    value: &str,
    converted: String,
    may_be_unavailable: bool,
    can_be_none: bool,
) -> String {
    if !may_be_unavailable {
        converted
    } else if can_be_none {
        format!(
            "(None if ({value} is None or _DynWin32.is_unavailable({value})) else ({converted}))"
        )
    } else {
        format!("(None if _DynWin32.is_unavailable({value}) else ({converted}))")
    }
}

fn render_result_conversion_py(
    typ: &PySurfaceType,
    conversion: PyConversion,
    value: &str,
    may_be_unavailable: bool,
    can_be_none: bool,
    layout_symbol: Option<&str>,
    pod_structs: &BTreeMap<String, PyPodStruct>,
) -> String {
    let converted = if let PySurfaceType::NativeStruct(name) = typ {
        let symbol = layout_symbol.unwrap_or(name);
        let native_expr = format!("_to_native_struct({value}, _NATIVE_LAYOUT_{symbol})");
        if pod_structs.contains_key(symbol) {
            format!("{symbol}.from_native({native_expr})")
        } else {
            native_expr
        }
    } else if let PySurfaceType::Enum(enum_name) = typ {
        format!("_to_enum({enum_name}, _DynWin32.to_int({value}))")
    } else {
        render_output_conversion_py(conversion, value)
    };
    render_optional_conversion_py(value, converted, may_be_unavailable, can_be_none)
}

fn render_output_conversion_py(conversion: PyConversion, value: &str) -> String {
    match conversion {
        PyConversion::ToBool => format!("_DynWin32.to_bool({value})"),
        PyConversion::ToInt => format!("_DynWin32.to_int({value})"),
        PyConversion::ToFloat => format!("_DynWin32.to_float({value})"),
        PyConversion::ToResource => format!("_DynWin32.to_resource({value})"),
        PyConversion::ToResourceOrHandle => format!("_DynWin32.to_resource_or_handle({value})"),
        PyConversion::ToOwnedString => format!("_DynWin32.to_string_value({value})"),
        PyConversion::ToOwnedCom => format!("_DynWin32.to_com_object({value})"),
        PyConversion::ToNativeAggregate => {
            unreachable!("native aggregate output requires its layout descriptor")
        }
        _ => unreachable!("input conversion cannot be used as a result conversion"),
    }
}

fn expected_length_expr(
    parameter_index: usize,
    parameter: &PyParameter,
    counted_buffers: &BTreeMap<usize, BTreeSet<usize>>,
) -> Option<String> {
    if counted_buffers.contains_key(&parameter_index) {
        Some(format!("_buf_len_{parameter_index}"))
    } else {
        parameter.minimum_bytes.map(|minimum| minimum.to_string())
    }
}

fn render_input_py(
    input: &PyInputExpression,
    function: &PyFunction,
    symbols: &BTreeMap<(String, String), String>,
    pod_structs: &BTreeMap<String, PyPodStruct>,
    counted_buffers: &BTreeMap<usize, BTreeSet<usize>>,
) -> String {
    match input {
        PyInputExpression::Surface {
            parameter_index,
            conversion,
        } => {
            let parameter = &function.parameters[*parameter_index];
            let value = &parameter.name;
            let py_null = py_bool(parameter.nullable);
            match conversion {
                PyConversion::Bool8 => format!("_DynWin32.bool8({value})"),
                PyConversion::Bool32 => format!("_DynWin32.bool32({value})"),
                PyConversion::I8 => format!("_DynWin32.i8({value})"),
                PyConversion::U8 => format!("_DynWin32.u8({value})"),
                PyConversion::I16 => format!("_DynWin32.i16({value})"),
                PyConversion::U16 => format!("_DynWin32.u16({value})"),
                PyConversion::I32 => format!("_DynWin32.i32({value})"),
                PyConversion::U32 => format!("_DynWin32.u32({value})"),
                PyConversion::U32Flags => format!("_u32_flags({value})"),
                PyConversion::I64 => format!("_DynWin32.i64({value})"),
                PyConversion::U64 => format!("_DynWin32.u64({value})"),
                PyConversion::Isize => format!("_DynWin32.isize({value})"),
                PyConversion::Usize => format!("_DynWin32.usize({value})"),
                PyConversion::F32 => format!("_DynWin32.f32({value})"),
                PyConversion::F64 => format!("_DynWin32.f64({value})"),
                PyConversion::Handle => format!("_DynWin32.handle({value}, {py_null})"),
                PyConversion::DataPointer => {
                    let expected =
                        expected_length_expr(*parameter_index, parameter, counted_buffers);
                    if parameter.alignment.unwrap_or(1) > 1 {
                        let align = parameter.alignment.unwrap();
                        match expected {
                            Some(exp) => format!(
                                "_DynWin32.aligned_data_pointer({value}, {align}, {py_null}, {exp})"
                            ),
                            None => {
                                format!(
                                    "_DynWin32.aligned_data_pointer({value}, {align}, {py_null})"
                                )
                            }
                        }
                    } else {
                        match expected {
                            Some(exp) => {
                                format!("_DynWin32.data_pointer({value}, {py_null}, {exp})")
                            }
                            None => format!("_DynWin32.data_pointer({value}, {py_null})"),
                        }
                    }
                }
                PyConversion::WritableDataPointer => {
                    let expected =
                        expected_length_expr(*parameter_index, parameter, counted_buffers);
                    if parameter.alignment.unwrap_or(1) > 1 {
                        let align = parameter.alignment.unwrap();
                        match expected {
                            Some(exp) => format!(
                                "_DynWin32.aligned_writable_data_pointer({value}, {align}, {py_null}, {exp})"
                            ),
                            None => format!(
                                "_DynWin32.aligned_writable_data_pointer({value}, {align}, {py_null})"
                            ),
                        }
                    } else {
                        match expected {
                            Some(exp) => format!(
                                "_DynWin32.writable_data_pointer({value}, {py_null}, {exp})"
                            ),
                            None => format!("_DynWin32.writable_data_pointer({value}, {py_null})"),
                        }
                    }
                }
                PyConversion::WideString => format!("_DynWin32.wide_string({value}, {py_null})"),
                PyConversion::AnsiString => format!("_DynWin32.ansi_string({value}, {py_null})"),
                PyConversion::WideMultiString => {
                    format!("_DynWin32.wide_multi_string({value}, {py_null})")
                }
                PyConversion::AnsiMultiString => {
                    format!("_DynWin32.ansi_multi_string({value}, {py_null})")
                }
                PyConversion::ResourceInput(cleanup) => {
                    format!(
                        "_DynWin32.resource({value}, {})",
                        py_string_literal(cleanup_name(*cleanup))
                    )
                }
                PyConversion::ToInt
                | PyConversion::ToFloat
                | PyConversion::ToBool
                | PyConversion::ToResource
                | PyConversion::ToResourceOrHandle
                | PyConversion::ToOwnedString
                | PyConversion::ToOwnedCom
                | PyConversion::ToNativeAggregate => {
                    unreachable!("result conversion cannot be an input")
                }
            }
        }
        PyInputExpression::BufferLength {
            parameter_index,
            divisor,
            abi,
        } => {
            let len_var = format!("_buf_len_{parameter_index}");
            let count = if *divisor == 1 {
                len_var
            } else {
                format!("{len_var} // {divisor}")
            };
            format!("_DynWin32.{}({count})", py_abi_constructor(*abi))
        }
        PyInputExpression::NullPointer => "_DynWin32.null_pointer()".into(),
        PyInputExpression::FixedIid(bytes) => {
            format!("_DynWin32.aligned_data_pointer(bytes({bytes:?}), 4, False)")
        }
        PyInputExpression::Zero(abi) => render_zero_py(*abi),
        PyInputExpression::NativeAggregate {
            parameter_index,
            layout,
            nullable,
            by_value,
        } => {
            let value = &function.parameters[*parameter_index].name;
            let symbol = symbols
                .get(&(layout.namespace.clone(), layout.name.clone()))
                .expect("resolved aggregate symbol");
            let unwrapped = if pod_structs.contains_key(symbol) {
                if *nullable {
                    format!("(None if {value} is None else _unwrap_native_struct({value}))")
                } else {
                    format!("_unwrap_native_struct({value})")
                }
            } else {
                value.clone()
            };
            if *by_value {
                format!("_native_struct_value({unwrapped}, _NATIVE_LAYOUT_{symbol})")
            } else {
                format!(
                    "_native_struct({unwrapped}, _NATIVE_LAYOUT_{symbol}, {})",
                    py_bool(*nullable)
                )
            }
        }
        PyInputExpression::ScalarPointer {
            parameter_index,
            scalar,
            nullable,
        } => {
            let value = &function.parameters[*parameter_index].name;
            let kind = py_string_literal(scalar_pointer_kind(*scalar));
            let alignment = scalar_pointer_alignment(*scalar);
            let converted = format!(
                "_DynWin32.aligned_data_pointer(_scalar_pointer({kind}, {value}), {alignment}, False)"
            );
            if *nullable {
                format!("(_DynWin32.null_pointer() if {value} is None else {converted})")
            } else {
                converted
            }
        }
        PyInputExpression::ComInterface {
            parameter_index,
            iid,
            call_scoped,
        } => {
            let param = &function.parameters[*parameter_index];
            format!(
                "_DynWin32.com_object({}, {}, {}{})",
                param.name,
                py_string_literal(iid),
                py_bool(param.nullable),
                if *call_scoped { ", True" } else { "" }
            )
        }
        PyInputExpression::StringPointerPointer {
            parameter_index,
            encoding,
            nullable,
        } => {
            let value = &function.parameters[*parameter_index].name;
            let py_null = py_bool(*nullable);
            match encoding {
                StringEncoding::Wide => {
                    format!("_DynWin32.wide_string_pointer_pointer({value}, {py_null})")
                }
                StringEncoding::Ansi => {
                    format!("_DynWin32.ansi_string_pointer_pointer({value}, {py_null})")
                }
            }
        }
    }
}

fn py_abi_constructor(abi: AbiType) -> &'static str {
    match abi {
        AbiType::Bool32 => "bool32",
        AbiType::I8 => "i8",
        AbiType::U8 => "u8",
        AbiType::I16 => "i16",
        AbiType::U16 => "u16",
        AbiType::I32 => "i32",
        AbiType::U32 => "u32",
        AbiType::I64 => "i64",
        AbiType::U64 => "u64",
        AbiType::F32 => "f32",
        AbiType::F64 => "f64",
        AbiType::Pointer | AbiType::OwnedWideString | AbiType::OwnedAnsiString => "null_pointer",
        AbiType::FunctionPointer | AbiType::Handle => "handle",
    }
}

fn render_zero_py(abi: AbiType) -> String {
    match abi {
        AbiType::Bool32 => "_DynWin32.bool32(False)".into(),
        AbiType::I8 => "_DynWin32.i8(0)".into(),
        AbiType::U8 => "_DynWin32.u8(0)".into(),
        AbiType::I16 => "_DynWin32.i16(0)".into(),
        AbiType::U16 => "_DynWin32.u16(0)".into(),
        AbiType::I32 => "_DynWin32.i32(0)".into(),
        AbiType::U32 => "_DynWin32.u32(0)".into(),
        AbiType::I64 => "_DynWin32.i64(0)".into(),
        AbiType::U64 => "_DynWin32.u64(0)".into(),
        AbiType::F32 => "_DynWin32.f32(0.0)".into(),
        AbiType::F64 => "_DynWin32.f64(0.0)".into(),
        AbiType::Pointer | AbiType::OwnedWideString | AbiType::OwnedAnsiString => {
            "_DynWin32.null_pointer()".into()
        }
        AbiType::FunctionPointer | AbiType::Handle => "_DynWin32.handle(0, True)".into(),
    }
}

fn render_async_function_py(out: &mut String, function: &PyAsyncFunction) {
    let runtime_method = match function.kind {
        AsyncIoKind::Read => "begin_read_file",
        AsyncIoKind::Write => "begin_write_file",
        AsyncIoKind::ConnectNamedPipe => {
            out.push_str(&format!(
                "async def {}(pipe: _DynWin32Resource[_dw_Any]) -> None:\n    await _DynWin32.begin_connect_named_pipe(pipe)\n\n\n",
                function.py_name
            ));
            return;
        }
        AsyncIoKind::ReadDirectoryChanges => {
            out.push_str(&format!(
                "async def {}(directory: _DynWin32Resource[_dw_Any], buffer: _dw_Any, watch_subtree: bool, notify_filter: int) -> tuple[int, bool]:\n    count = await _DynWin32.begin_read_directory_changes(directory, buffer, watch_subtree, notify_filter)\n    return count, count == 0\n\n\n",
                function.py_name
            ));
            return;
        }
    };
    out.push_str(&format!(
        "async def {}(file: _DynWin32Resource[_dw_Any], buffer: _dw_Any, offset: int = 0) -> int:\n\
         \x20   return await _DynWin32.{runtime_method}(file, buffer, offset)\n\n\n",
        function.py_name
    ));
}

fn py_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}
