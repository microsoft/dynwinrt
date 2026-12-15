// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python enum, interface, and delegate generation.

use super::imports::{
    collect_identifiers, emit_type_checking_imports, filter_relative_import_lines,
    format_filtered_from_import, format_py_type_import,
};
use super::structs::{generate_struct_helpers, generate_struct_imports_filtered};
use super::*;
use crate::codegen::winrt::python::collections::{
    CollectionInputContract, CollectionKind, interface_kind, is_iproperty_value,
    map_dispatch_companion_identity, map_iterable_identity, non_null_json_collection,
    observable_collection_identity, observable_map_identity, observable_vector_identity,
    property_set_observable_map_identity, runtime_mixin,
};
use crate::codegen::winrt::python::member_plan::{
    PlannedMember, interface_instance_interfaces, interface_member_plan,
};
use crate::codegen::winrt::python::shared::{
    collect_python_iface_all_methods, collect_python_iface_generic_identities,
    collect_python_iface_type_imports_by_identity, collect_python_iface_used_structs,
};
use crate::codegen::winrt::python::signature::type_needs_object_temps;
use crate::meta::CollectionInputRole;
use crate::types::{TypeIdentity, TypeIdentityKind};

/// Generate a Python file for a single enum.
pub fn generate_enum(context: &PythonProjectionContext, en: &TypeMeta) -> Option<String> {
    let (members, is_flags, enum_doc, enum_dep) = match en {
        TypeMeta::Enum {
            members,
            is_flags,
            doc,
            deprecated,
            ..
        } => (members, *is_flags, doc.as_deref(), deprecated.as_deref()),
        _ => return None,
    };
    let name = context.projected_name_for_type(en);

    let mut out = String::new();
    out.push_str(HEADER);
    if is_flags {
        out.push_str("from enum import IntFlag, KEEP\n");
    } else {
        out.push_str("from enum import IntEnum\n");
    }
    if enum_dep.is_some() {
        out.push_str(&format!(
            "from ._runtime import {}\n",
            context.support_symbol_import(PythonSupportSymbol::Deprecated)
        ));
    }
    out.push_str("\n\n");
    out.push_str(&super::super::shared::py_deprecated_decorator(
        context, "", enum_dep, None,
    ));
    if is_flags {
        out.push_str(&format!("class {}(IntFlag, boundary=KEEP):\n", name));
    } else {
        out.push_str(&format!("class {}(IntEnum):\n", name));
    }
    let type_ds = if context.emit_runtime_xml_docs() {
        let type_doc = crate::codegen::winrt::shared::docs::DocText {
            summary: enum_doc,
            deprecated: enum_dep,
            ..Default::default()
        };
        crate::codegen::winrt::python::docs::format_pydoc(&type_doc, "    ")
    } else {
        String::new()
    };
    out.push_str(&type_ds);
    if members.is_empty() {
        if type_ds.is_empty() {
            out.push_str("    pass\n");
        }
    } else {
        for member in members {
            let member_name = if is_py_reserved(&member.name) {
                format!("{}_", member.name)
            } else {
                member.name.clone()
            };
            if context.emit_runtime_xml_docs()
                && let Some(d) = member.doc.as_deref()
            {
                for line in d.lines() {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        out.push_str(&format!("    # {trimmed}\n"));
                    }
                }
            }
            out.push_str(&format!(
                "    {} = {}\n",
                member_name,
                member.numeric_value(en.underlying_type())
            ));
        }
    }
    Some(out)
}

/// Generate a Python file for a WinRT interface (non-exclusive).
pub fn generate_interface(context: &PythonProjectionContext, iface: &InterfaceMeta) -> String {
    let used_structs = collect_python_iface_used_structs(iface);
    let type_imports = collect_python_iface_type_imports_by_identity(iface);
    let context = context.for_interface_module(iface, &used_structs);
    let context = context.as_ref();
    let registration_symbol = context.registration_symbol(iface);
    let mut projected_iface = iface.clone();
    projected_iface.name = context.projected_name_for_interface(iface);
    let iface = &projected_iface;
    let is_delegate = iface.is_delegate();
    if is_delegate {
        return generate_delegate(context, iface);
    }
    let implementation = super::super::implementation::project(context, iface);
    let plan = interface_member_plan(iface, context);
    let instance_ifaces = interface_instance_interfaces(iface);
    let all_methods = collect_python_iface_all_methods(iface);

    let is_element_factory =
        iface.namespace == "Microsoft.UI.Xaml" && iface.name == "IElementFactory";
    let collection_kind = interface_kind(iface);
    let observable_vector = observable_vector_identity(iface);
    let observable_map = observable_map_identity(iface);
    let property_set_companion = property_set_observable_map_identity(iface)
        .filter(|identity| context.contains_identity(identity));
    let map_dispatch_companion = if property_set_observable_map_identity(iface).is_some() {
        property_set_companion
            .as_ref()
            .and_then(|_| map_dispatch_companion_identity(iface))
            .filter(|identity| context.contains_identity(identity))
    } else {
        map_dispatch_companion_identity(iface)
    };
    let is_buffer =
        crate::codegen::winrt::is_ibuffer_interface(&iface.namespace, &iface.name, &iface.iid);
    let is_memory_buffer = crate::codegen::winrt::is_memory_buffer_interface(
        &iface.namespace,
        &iface.name,
        &iface.iid,
    );
    let has_buffer_protocol = is_buffer || is_memory_buffer;
    let observable_collection = observable_collection_identity(iface);

    let mut body = String::new();

    // IID constant(s)
    let mut declared_iids = HashSet::new();
    if let Some(iid_expr) = py_interface_iid_expr(iface) {
        let iid_name = format!("IID_{}", iface.name);
        declared_iids.insert(iid_name.clone());
        body.push_str(&format!("{iid_name} = {iid_expr}\n"));
    }
    // Inline IIDs/registrations only for required interfaces that do not exist as peer modules.
    let mut inline_required_ifaces: Vec<&InterfaceMeta> = Vec::new();
    for req in instance_ifaces.iter().skip(1) {
        if !context.contains_identity(&req.type_identity()) {
            let symbol = context.reference_name(&req.type_identity());
            let iid_name = format!("IID_{symbol}");
            if declared_iids.insert(iid_name.clone())
                && let Some(iid_expr) = py_interface_iid_expr(req)
            {
                body.push_str(&format!("{iid_name} = {iid_expr}\n"));
            }
            inline_required_ifaces.push(*req);
        }
    }
    let mut argument_iids = Vec::new();
    for method in &all_methods {
        for parameter in get_in_params(method) {
            py_collect_argument_iid_consts(&parameter.typ, &mut argument_iids);
        }
    }
    argument_iids.sort();
    argument_iids.dedup();
    for (name, iid) in argument_iids {
        let symbol = context.argument_iid_reference(&name);
        if declared_iids.insert(symbol.to_string()) {
            body.push_str(&format!("{symbol} = WinGUID.parse('{iid}')\n"));
        }
    }
    body.push('\n');

    // Interface registration
    let mut lazy_reg_entries = vec![(
        registration_symbol.clone(),
        py_interface_get_fn(&registration_symbol),
    )];
    body.push_str(&py_generate_interface_registration(
        iface,
        &registration_symbol,
        &iface.name,
        context,
    ));
    body.push('\n');
    for req in &inline_required_ifaces {
        let symbol = context.reference_name(&req.type_identity());
        let reg_var = context.registration_symbol(req);
        lazy_reg_entries.push((reg_var.clone(), py_interface_get_fn(&reg_var)));
        body.push_str(&py_generate_interface_registration(
            req, &reg_var, &symbol, context,
        ));
        body.push('\n');
    }

    // Struct helpers
    if !context.is_packaged() {
        for s in &used_structs {
            body.push_str(&generate_struct_helpers(context, s));
            body.push('\n');
        }
    }

    body.push_str(&implementation.declarations);
    body.push_str(&implementation.support_code);

    // Wrapper class
    let iface_base = if implementation.supported {
        context.support_symbol_reference(PythonSupportSymbol::ImplementableInterfaceBase)
    } else {
        context.support_symbol_reference(PythonSupportSymbol::UnsupportedInterfaceBase)
    };
    let iface_dep = super::super::shared::py_deprecated_decorator(
        context,
        "",
        iface.deprecated.as_deref(),
        None,
    );
    if let Some(identity) = &observable_collection {
        let companion_name = context.projected_name(identity);
        body.push_str(&format!(
            "\n{iface_dep}class {}({}):\n",
            iface.name,
            py_runtime_symbol(context, identity, &companion_name)
        ));
    } else if let Some(identity) = &property_set_companion {
        let companion_name = context.projected_name(identity);
        body.push_str(&format!(
            "\n{iface_dep}class {}({}):\n",
            iface.name,
            py_runtime_symbol(context, identity, &companion_name)
        ));
    } else if let Some(mixin) = collection_kind.and_then(runtime_mixin) {
        body.push_str(&format!(
            "\n{iface_dep}class {}({mixin}, {iface_base}):\n",
            iface.name
        ));
    } else if has_buffer_protocol {
        body.push_str(&format!(
            "\n{iface_dep}class {}(_DynWinRTBufferBase, {iface_base}):\n",
            iface.name
        ));
    } else {
        body.push_str(&format!(
            "\n{iface_dep}class {}({iface_base}):\n",
            iface.name
        ));
    }
    if context.emit_runtime_xml_docs() {
        let doc = crate::codegen::winrt::shared::docs::DocText {
            summary: iface.doc.as_deref(),
            deprecated: iface.deprecated.as_deref(),
            ..Default::default()
        };
        body.push_str(&crate::codegen::winrt::python::docs::format_pydoc(
            &doc, "    ",
        ));
    }
    body.push_str("    _dynwinrt_interface_type = True\n");
    body.push_str(&format!(
        "    _dynwinrt_full_name = '{}.{}'\n",
        iface.namespace, iface.name
    ));
    if !iface.iid.is_empty() || iface.generic_piid.is_some() {
        body.push_str(&format!(
            "    _dynwinrt_interface_iid = IID_{}\n",
            iface.name
        ));
    } else {
        body.push_str("    _dynwinrt_interface_iid = None\n");
    }
    body.push_str(&format!(
        "    _dynwinrt_interface_reg = {}({})\n",
        context.support_symbol_reference(PythonSupportSymbol::LazyReg),
        py_interface_get_fn(&registration_symbol)
    ));
    body.push_str(&format!(
        "    _dynwinrt_interface_method = staticmethod({})\n",
        py_interface_method_fn(&registration_symbol)
    ));
    if plan.closable_helpers.close {
        body.push_str("    _dynwinrt_closable = True\n");
    }
    if property_set_companion.is_none() {
        body.push_str(&super::super::collections::protocol_helper_methods(
            iface,
            &plan.collection_helpers,
            &iface.name,
            context,
            super::super::nullability::AnnotationSurface::Runtime,
            CollectionInputContract::General,
            4,
        ));
    }
    body.push_str(&implementation.factory_body);
    if matches!(
        collection_kind,
        Some(CollectionKind::Mapping | CollectionKind::MutableMapping)
    ) {
        emit_map_dispatch(&mut body, &format!("IID_{}", iface.name), "_obj");
    } else if let Some(identity) = &map_dispatch_companion {
        let companion_name = context.projected_name(identity);
        emit_map_dispatch(
            &mut body,
            &py_runtime_symbol(context, identity, &format!("IID_{companion_name}")),
            "_obj",
        );
    }
    if observable_collection.is_none()
        && property_set_companion.is_none()
        && let Some(kind) = super::super::collections::projected_interface_kind(iface)
    {
        let args = super::super::collections::projected_collection_args(iface);
        emit_collection_types(&mut body, kind, &args);
    }
    if let Some(contract) =
        collection_kind.and_then(|kind| non_null_json_collection(kind, &iface.generic_args))
    {
        body.push_str(&format!(
            "    _dynwinrt_non_null_collection_contract = (WinGUID.parse('{}'), '{}')\n",
            contract.class_iid, contract.class_name
        ));
    }
    if let Some(identity) = &observable_collection {
        let companion_name = context.projected_name(identity);
        let companion_expr = py_runtime_symbol(context, identity, &companion_name);
        body.push_str("    def _set_native(self, obj: DynWinRTValue, *, cache=True, _iid=None):\n");
        body.push_str(&format!(
            "        _observable_obj = obj.cast(IID_{})\n",
            iface.name
        ));
        body.push_str(&format!(
            "        try:\n\
             \x20           _companion = {companion_expr}\n\
             \x20           _companion._set_native(\n\
             \x20               self,\n\
             \x20               obj,\n\
             \x20               cache=cache,\n\
             \x20               _iid=_companion._dynwinrt_interface_iid,\n\
             \x20               _extra_native=(('_observable_obj', _observable_obj),),\n\
             \x20           )\n\
             \x20       except BaseException:\n\
             \x20           _observable_obj.release()\n\
             \x20           raise\n\n"
        ));
    } else if let Some(identity) = &property_set_companion {
        let companion_name = context.projected_name(identity);
        let companion_expr = py_runtime_symbol(context, identity, &companion_name);
        body.push_str("    def _set_native(self, obj: DynWinRTValue, *, cache=True, _iid=None):\n");
        body.push_str(&format!(
            "        _property_set_obj = obj.cast(IID_{})\n\
             \x20       _property_set_obj.release()\n\
             \x20       _companion = {companion_expr}\n\
             \x20       _companion._set_native(self, obj, cache=cache)\n\n",
            iface.name
        ));
    }

    // static create() for IVector<T> and IMap<K,V>
    if let Some(ref piid) = iface.generic_piid {
        if piid == "5917eb53-50b4-4a0d-b309-65862b3f1dbc" && iface.generic_args.len() == 1 {
            let elem_type = py_dynwinrt_type(&iface.generic_args[0]);
            let elem_annotation =
                crate::codegen::winrt::python::type_helpers::py_collection_input_type(
                    &iface.generic_args[0],
                    context,
                );
            let wrap = py_wrap_collection_item(
                "item",
                &iface.generic_args[0],
                CollectionInputRole::Element,
                context,
            );
            let vector_identity = observable_vector
                .as_ref()
                .expect("observable vector companion");
            let vector_name = context.projected_name(vector_identity);
            let needs_temps = type_needs_object_temps(&iface.generic_args[0]);
            body.push_str("    @staticmethod\n");
            body.push_str(&format!(
                "    def create(items: Iterable[{}]) -> '{}':\n",
                elem_annotation, iface.name
            ));
            if needs_temps {
                let release = context.support_symbol_reference(PythonSupportSymbol::ReleaseTemps);
                body.push_str("        _temps: list[DynWinRTValue] = []\n        try:\n");
                body.push_str(&format!(
                    "            return {}(_dynwinrt_new_vector(items, lambda item: {}, {}))\n",
                    iface.name, wrap, elem_type
                ));
                body.push_str(&format!(
                    "        finally:\n            {release}(_temps)\n\n"
                ));
            } else {
                body.push_str(&format!(
                    "        return {}(_dynwinrt_new_vector(items, lambda item: {}, {}))\n\n",
                    iface.name, wrap, elem_type
                ));
            }
            body.push_str(&format!("    def as_vector(self) -> '{}':\n", vector_name));
            body.push_str(&format!("        return {}(self._obj)\n", {
                py_runtime_symbol(context, vector_identity, &vector_name)
            }));
            body.push('\n');
        } else if piid == "65df2bf5-bf39-41b5-aebc-5a9d865e472b" && iface.generic_args.len() == 2 {
            if let Some(map_identity) = observable_map.as_ref() {
                let map_name = context.projected_name(map_identity);
                body.push_str(&format!("    def as_map(self) -> '{}':\n", map_name));
                body.push_str(&format!(
                    "        return {}(self._obj)\n\n",
                    py_runtime_symbol(context, map_identity, &map_name)
                ));
            }
        } else if piid == "913337e9-11a1-4345-a3a2-4e7f956e222d" && iface.generic_args.len() == 1 {
            let elem_type = py_dynwinrt_type(&iface.generic_args[0]);
            let elem_annotation =
                crate::codegen::winrt::python::type_helpers::py_collection_input_type(
                    &iface.generic_args[0],
                    context,
                );
            let wrap = py_wrap_collection_item(
                "item",
                &iface.generic_args[0],
                CollectionInputRole::Element,
                context,
            );
            let needs_temps = type_needs_object_temps(&iface.generic_args[0]);
            body.push_str("    @staticmethod\n");
            body.push_str(&format!(
                "    def create(items: Iterable[{}]) -> '{}':\n",
                elem_annotation, iface.name
            ));
            if needs_temps {
                let release = context.support_symbol_reference(PythonSupportSymbol::ReleaseTemps);
                body.push_str("        _temps: list[DynWinRTValue] = []\n        try:\n");
                body.push_str(&format!(
                    "            return {}(_dynwinrt_new_vector(items, lambda item: {}, {}))\n",
                    iface.name, wrap, elem_type
                ));
                body.push_str(&format!(
                    "        finally:\n            {release}(_temps)\n\n"
                ));
            } else {
                body.push_str(&format!(
                    "        return {}(_dynwinrt_new_vector(items, lambda item: {}, {}))\n",
                    iface.name, wrap, elem_type
                ));
                body.push('\n');
            }
        } else if piid == "3c2925fe-8519-45c1-aa79-197b6718c1c1" && iface.generic_args.len() == 2 {
            let key_type = py_dynwinrt_type(&iface.generic_args[0]);
            let val_type = py_dynwinrt_type(&iface.generic_args[1]);
            let mapping_input = crate::codegen::winrt::python::type_helpers::py_mapping_input_type(
                &iface.generic_args[0],
                &iface.generic_args[1],
                context,
            );
            let wrap_key = py_wrap_collection_item(
                "item",
                &iface.generic_args[0],
                CollectionInputRole::Key,
                context,
            );
            let wrap_value = py_wrap_collection_item(
                "item",
                &iface.generic_args[1],
                CollectionInputRole::Value,
                context,
            );
            let needs_temps = type_needs_object_temps(&iface.generic_args[0])
                || type_needs_object_temps(&iface.generic_args[1]);
            body.push_str("    @staticmethod\n");
            body.push_str(&format!(
                "    def create(items: {}) -> '{}':\n",
                mapping_input, iface.name
            ));
            if needs_temps {
                let release = context.support_symbol_reference(PythonSupportSymbol::ReleaseTemps);
                body.push_str("        _temps: list[DynWinRTValue] = []\n        try:\n");
                body.push_str(&format!(
                    "            return {}(_dynwinrt_new_map(items, lambda item: {}, lambda item: {}, {}, {}))\n",
                    iface.name, wrap_key, wrap_value, key_type, val_type
                ));
                body.push_str(&format!(
                    "        finally:\n            {release}(_temps)\n\n"
                ));
            } else {
                body.push_str(&format!(
                    "        return {}(_dynwinrt_new_map(items, lambda item: {}, lambda item: {}, {}, {}))\n",
                    iface.name, wrap_key, wrap_value, key_type, val_type
                ));
                body.push('\n');
            }
        }
    }

    if is_iproperty_value(iface) && !plan.has_defined_name("unbox") {
        let unbox = context.support_symbol_reference(PythonSupportSymbol::UnboxObject);
        body.push_str(&format!(
            "    def unbox(self, preserve_type: bool = False):\n\
             \x20       \"\"\"Unbox this WinRT IPropertyValue into a Python value.\"\"\"\n\
             \x20       return {unbox}(self._obj, preserve_type=preserve_type)\n\n"
        ));
    }

    if is_buffer {
        body.push_str(
            "    @staticmethod\n\
             \x20   def from_bytes(data: bytes | bytearray | memoryview) -> 'IBuffer':\n\
             \x20       \"\"\"Create an owned IBuffer by copying bytes, bytearray, or memoryview data.\"\"\"\n\
             \x20       return IBuffer._from_native(DynWinRTValue.from_bytes(data))\n\n\
             \x20   def to_bytes(self) -> bytes:\n\
             \x20       \"\"\"Copy the initialized IBuffer data into a new bytes object.\"\"\"\n\
             \x20       return self._obj.to_bytes()\n\n",
        );
    }

    if is_element_factory {
        let class_name = |name| {
            context.projected_name(&TypeIdentity::named(
                TypeIdentityKind::Class,
                "Microsoft.UI.Xaml",
                name,
            ))
        };
        let get_args = py_runtime_named_symbol(
            context,
            TypeIdentityKind::Class,
            "Microsoft.UI.Xaml",
            "ElementFactoryGetArgs",
            &class_name("ElementFactoryGetArgs"),
        );
        let recycle_args = py_runtime_named_symbol(
            context,
            TypeIdentityKind::Class,
            "Microsoft.UI.Xaml",
            "ElementFactoryRecycleArgs",
            &class_name("ElementFactoryRecycleArgs"),
        );
        let ui_element_iid = py_runtime_named_symbol(
            context,
            TypeIdentityKind::Class,
            "Microsoft.UI.Xaml",
            "UIElement",
            &format!(
                "IID_{}",
                context.reference_name(&TypeIdentity::named(
                    TypeIdentityKind::Interface,
                    "Microsoft.UI.Xaml",
                    "IUIElement",
                ))
            ),
        );
        body.push_str(
            r#"    @staticmethod
    def create(get_element, recycle_element):
        elements = {}
        callback_state = [True]

        class RecycleArgsProxy:
            def __init__(self, source, element):
                object.__setattr__(self, '_source', source)
                object.__setattr__(self, '_element', element)

            @property
            def element(self):
                return self._element

            def __getattr__(self, name):
                return getattr(self._source, name)

            def __setattr__(self, name, value):
                if name == 'element':
                    object.__setattr__(self, '_element', value)
                setattr(self._source, name, value)

"#,
        );
        body.push_str(&format!(
            "        def get_native(args):\n\
             \x20           if not callback_state[0]:\n\
             \x20               raise RuntimeError('IElementFactory callbacks have been released.')\n\
             \x20           projected_args = {get_args}._from_native(args)\n\
             \x20           element = get_element(projected_args)\n\
             \x20           native = getattr(element, '_obj', element)\n\
             \x20           if not isinstance(native, DynWinRTValue):\n\
             \x20               raise TypeError('get_element must return a projected UIElement.')\n\
             \x20           native_element = native.cast({ui_element_iid})\n\
             \x20           if not callback_state[0]:\n\
             \x20               native_element.release()\n\
             \x20               raise RuntimeError('IElementFactory callbacks have been released.')\n\
             \x20           elements[native_element.identity_raw()] = element\n\
             \x20           return native_element\n\n"
        ));
        body.push_str(&format!(
            "        def recycle_native(args):\n\
             \x20           if not callback_state[0]:\n\
             \x20               raise RuntimeError('IElementFactory callbacks have been released.')\n\
             \x20           projected_args = {recycle_args}._from_native(args)\n\
             \x20           projected_element = projected_args.element\n\
             \x20           if projected_element is None:\n\
             \x20               if not callback_state[0]:\n\
             \x20                   raise RuntimeError('IElementFactory callbacks have been released.')\n\
             \x20               recycle_element(projected_args)\n\
             \x20               return\n\
             \x20           native = getattr(projected_element, '_obj', projected_element)\n\
             \x20           element = elements.pop(native.identity_raw(), projected_element)\n\
             \x20           if not callback_state[0]:\n\
             \x20               raise RuntimeError('IElementFactory callbacks have been released.')\n\
             \x20           recycle_element(RecycleArgsProxy(projected_args, element))\n\n"
        ));
        body.push_str(&format!(
            "        implementation = DynWinRtElementFactory.create(\n\
             \x20           {ui_element_iid}, get_native, recycle_native\n\
             \x20       )\n\
             \x20       factory = IElementFactory._from_native(implementation.to_value())\n\
             \x20       factory._element_factory_implementation = implementation\n\
             \x20       factory._element_factory_elements = elements\n\
             \x20       factory._element_factory_callback_state = callback_state\n\
             \x20       _dynwinrt_track_projected(factory, 'Microsoft.UI.Xaml.IElementFactory')\n\
             \x20       return factory\n\n"
        ));
        body.push_str(
            "    def release_callbacks(self):\n\
             \x20       callback_state = getattr(self, '_element_factory_callback_state', None)\n\
             \x20       if callback_state is not None:\n\
             \x20           callback_state[0] = False\n\
             \x20       elements = getattr(self, '_element_factory_elements', None)\n\
             \x20       if elements is not None:\n\
             \x20           elements.clear()\n\
             \x20       implementation = getattr(self, '_element_factory_implementation', None)\n\
             \x20       if implementation is not None:\n\
             \x20           implementation.release_callbacks()\n\
             \x20           self._element_factory_implementation = None\n\n",
        );
    }

    if matches!(
        collection_kind,
        Some(CollectionKind::Mapping | CollectionKind::MutableMapping)
    ) && let Some(iterable_identity) = map_iterable_identity(&iface.generic_args)
    {
        let iterable_name = context.projected_name(&iterable_identity);
        body.push_str("    def _iter_pairs(self):\n");
        body.push_str(&format!(
            "        return iter({}(self._obj))\n\n",
            py_runtime_symbol(context, &iterable_identity, &iterable_name)
        ));
    }

    // Instance methods across self + flattened required interfaces (reorder so
    // every @property getter comes before any cross-interface @x.setter).
    let primary_method_accessor = SlotAccessor::for_local(iface, &registration_symbol);
    let primary_obj_expr = if observable_collection.is_some() {
        "self._observable_obj"
    } else {
        "self._obj"
    };
    let property_getters = instance_ifaces
        .iter()
        .flat_map(|source| source.methods.iter())
        .filter(|method| method.is_property_getter)
        .filter_map(|method| method.name.strip_prefix("get_"))
        .map(str::to_string)
        .collect::<HashSet<_>>();
    #[allow(clippy::too_many_arguments)]
    fn make_overload<'a>(
        primary_iface: &InterfaceMeta,
        primary_method_accessor: &SlotAccessor,
        primary_obj_expr: &str,
        property_getters: &HashSet<String>,
        context: &PythonProjectionContext,
        source: &'a InterfaceMeta,
        method: &'a MethodMeta,
    ) -> InstanceOverload<'a> {
        let is_primary = std::ptr::eq(source, primary_iface);
        let (method_accessor, obj_expr, cast_iid_expr) = if is_primary {
            (
                primary_method_accessor.clone(),
                primary_obj_expr.to_string(),
                None,
            )
        } else {
            let req_id = source.type_identity();
            if context.contains_identity(&req_id) {
                let req_name = context.projected_name(&req_id);
                let method_accessor = SlotAccessor::Callable(format!(
                    "{}._dynwinrt_interface_method",
                    py_runtime_symbol(context, &req_id, &req_name)
                ));
                let iid_expr = py_runtime_symbol(context, &req_id, &format!("IID_{req_name}"));
                (method_accessor, "self._obj".to_string(), Some(iid_expr))
            } else {
                let symbol = context.reference_name(&req_id);
                (
                    SlotAccessor::for_local(source, &context.registration_symbol(source)),
                    "self._obj".to_string(),
                    Some(format!("IID_{symbol}")),
                )
            }
        };
        InstanceOverload {
            method_accessor,
            obj_expr,
            cast_iid_expr,
            method,
            sibling_methods: Some(source.methods.as_slice()),
            property_has_getter: !method.is_property_setter
                || method
                    .name
                    .strip_prefix("put_")
                    .is_some_and(|suffix| property_getters.contains(suffix)),
            input_contract: CollectionInputContract::General,
        }
    }
    let mut instance_members = Vec::new();
    let mut seen_getters = HashSet::new();
    let mut seen_setters = HashSet::new();
    let mut seen_event_adds = HashSet::new();
    let mut seen_event_removes = HashSet::new();
    for setter_phase in [false, true] {
        for source in &instance_ifaces {
            for method in reorder_getters_before_setters(&source.methods)
                .into_iter()
                .filter(|method| method.is_property_setter == setter_phase)
            {
                if method.is_property_getter && get_in_params(method).is_empty() {
                    let key =
                        to_snake_case(method.name.strip_prefix("get_").unwrap_or(&method.name));
                    if !seen_getters.insert(key) {
                        continue;
                    }
                } else if method.is_property_setter {
                    let key =
                        to_snake_case(method.name.strip_prefix("put_").unwrap_or(&method.name));
                    if !seen_setters.insert(key) {
                        continue;
                    }
                } else if method.is_event_add {
                    let key =
                        to_snake_case(method.name.strip_prefix("add_").unwrap_or(&method.name));
                    if !seen_event_adds.insert(key) {
                        continue;
                    }
                } else if method.is_event_remove {
                    let key =
                        to_snake_case(method.name.strip_prefix("remove_").unwrap_or(&method.name));
                    if !seen_event_removes.insert(key) {
                        continue;
                    }
                }
                instance_members.push((*source, method));
            }
        }
    }
    for member in plan.members(instance_members) {
        body.push('\n');
        body.push_str(&match member {
            PlannedMember::Accessor(source, method) => generate_instance_accessor(
                &make_overload(
                    iface,
                    &primary_method_accessor,
                    primary_obj_expr,
                    &property_getters,
                    context,
                    source,
                    method,
                ),
                context,
            ),
            PlannedMember::Group(group) => generate_instance_method_group(
                group,
                |candidate| {
                    make_overload(
                        iface,
                        &primary_method_accessor,
                        primary_obj_expr,
                        &property_getters,
                        context,
                        candidate.interface,
                        candidate.method,
                    )
                },
                context,
            ),
        });
    }
    let aliases = generate_instance_compatibility_aliases(
        &plan,
        |candidate| {
            make_overload(
                iface,
                &primary_method_accessor,
                primary_obj_expr,
                &property_getters,
                context,
                candidate.interface,
                candidate.method,
            )
        },
        context,
    );
    if !aliases.is_empty() {
        body.push('\n');
        body.push_str(&aliases);
    }
    if plan.closable_helpers.context {
        body.push_str(&generate_closable_methods(
            context,
            plan.closable_helpers.close,
        ));
    }
    if super::super::collections::is_property_set(iface)
        || observable_map.is_some()
        || observable_vector.is_some()
    {
        body.push_str(&format!("\n{name}Like = {name}\n", name = iface.name));
    }
    emit_module_lazy_getattr(&mut body, context, &[], &lazy_reg_entries);

    let used = collect_identifiers(&body);

    let mut type_checking_imports = Vec::new();
    let delegate_names = super::super::collect_referenced_delegate_names(&all_methods, context);
    let runtime_delegate_names =
        super::super::collect_runtime_delegate_names(&all_methods, context);
    let callable_delegate_names =
        super::super::collect_callable_delegate_names(&all_methods, &iface.generic_args, context);

    let collection_identities = collect_python_iface_generic_identities(iface);
    for identity in &collection_identities {
        let identity = context.normalize_identity(identity);
        if identity != iface.type_identity() && !delegate_names.contains(&identity) {
            let module = context.implementation_module(&identity);
            let name = context.projected_name(&identity);
            let reference_name = context.reference_name(&identity);
            let mut import = if name == reference_name {
                name.clone()
            } else {
                format!("{name} as {reference_name}")
            };
            if matches!(
                &identity,
                TypeIdentity::ClosedGeneric { namespace, name, .. }
                    if namespace == crate::meta::WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
                        && name == "IObservableMap"
            ) {
                if name == reference_name {
                    import.push_str(&format!(", {name}Like"));
                } else {
                    import.push_str(&format!(", {name}Like as {reference_name}Like"));
                }
            }
            type_checking_imports.push(format!("from .{module} import {import}  # noqa: F401\n"));
        }
    }
    for companion in observable_vector.iter().chain(observable_map.iter()) {
        if !collection_identities
            .iter()
            .any(|candidate| context.normalize_identity(candidate) == *companion)
        {
            let module = context.implementation_module(companion);
            let companion_name = context.projected_name(companion);
            let reference_name = context.reference_name(companion);
            let import = if companion_name == reference_name {
                companion_name
            } else {
                format!("{companion_name} as {reference_name}")
            };
            type_checking_imports.push(format!("from .{module} import {import}  # noqa: F401\n"));
        }
    }
    let mut sorted_delegates: Vec<_> = runtime_delegate_names.iter().collect();
    sorted_delegates.sort();
    for identity in &sorted_delegates {
        let module = context.implementation_module(identity);
        let dname = context.projected_name(identity);
        let reference_name = context.reference_name(identity);
        let mut imports = if dname == reference_name {
            format!("IID_{dname}, {dname}_PARAM_TYPES")
        } else {
            format!(
                "IID_{dname} as IID_{reference_name}, \
                 {dname}_PARAM_TYPES as {reference_name}_PARAM_TYPES"
            )
        };
        if callable_delegate_names.contains(*identity) {
            let callable =
                context.delegate_helper_for_identity(identity, "delegate-callable", "Callable");
            imports.push_str(&format!(", {callable}"));
        }
        type_checking_imports.push(format!("from .{module} import {imports}  # noqa: F401\n"));
    }
    let mut output_only_delegates: Vec<_> = callable_delegate_names
        .iter()
        .filter(|identity| {
            !runtime_delegate_names.contains(*identity) && **identity != iface.type_identity()
        })
        .collect();
    output_only_delegates.sort();
    for identity in output_only_delegates {
        let module = context.implementation_module(identity);
        let callable =
            context.delegate_helper_for_identity(identity, "delegate-callable", "Callable");
        type_checking_imports.push(format!("from .{module} import {callable}  # noqa: F401\n"));
    }
    let mut sorted_type_imports: Vec<_> = type_imports.iter().collect();
    sorted_type_imports
        .sort_by(|a, b| (&a.namespace, &a.name, &a.kind).cmp(&(&b.namespace, &b.name, &b.kind)));
    for r in &sorted_type_imports {
        let identity_kind = match r.kind {
            TypeKind::Class => TypeIdentityKind::Class,
            TypeKind::Enum => TypeIdentityKind::Enum,
            TypeKind::Interface => TypeIdentityKind::Interface,
        };
        let identity = context.normalize_identity(&TypeIdentity::named(
            identity_kind,
            r.namespace.clone(),
            r.name.clone(),
        ));
        if context.is_known_ref(r) && !delegate_names.contains(&identity) {
            type_checking_imports.push(format_py_type_import(
                context,
                &r.namespace,
                &r.name,
                r.kind,
            ));
        }
    }
    let type_checking_imports = filter_relative_import_lines(type_checking_imports, &used);

    let mut runtime_used = used.clone();
    if !type_checking_imports.is_empty() {
        runtime_used.insert("TYPE_CHECKING");
    }

    let mut out = String::new();
    out.push_str(HEADER);
    out.push_str(FUTURE_ANNOTATIONS);
    out.push_str(&filtered_runtime_imports(context, &runtime_used, &[]));
    out.push_str(&format_filtered_from_import(
        "typing",
        &["Protocol".into(), "TypedDict".into()],
        &used,
    ));
    if is_element_factory {
        out.push_str("from dynwinrt import DynWinRtElementFactory\n");
    }
    if observable_vector.is_none()
        && let Some(mixin) = collection_kind.and_then(runtime_mixin)
    {
        out.push_str(&format!("from dynwinrt.dynwinrt import {mixin}\n"));
    } else if has_buffer_protocol
        && observable_collection.is_none()
        && property_set_companion.is_none()
    {
        out.push_str("from dynwinrt.dynwinrt import _DynWinRTBufferBase\n");
    }
    if methods_have_async_output(all_methods.iter()) {
        out.push_str(&format_filtered_from_import(
            "dynwinrt",
            &["WinRTCoroutine".into(), "WinRTCoroutineWithProgress".into()],
            &used,
        ));
        out.push_str(&format_filtered_from_import(
            "dynwinrt.dynwinrt",
            &["_DynWinRTAsync".into(), "_DynWinRTAsyncWithProgress".into()],
            &used,
        ));
    }
    if context.is_packaged() {
        out.push_str(&generate_struct_imports_filtered(
            context,
            &used_structs,
            &used,
        ));
    }
    out.push('\n');
    emit_type_checking_imports(&mut out, type_checking_imports);
    out.push_str(&body);
    out
}

/// Generate a Python file for a delegate type.
fn generate_delegate(context: &PythonProjectionContext, iface: &InterfaceMeta) -> String {
    let used_structs = collect_used_structs_from_iface(iface);

    let mut body = String::new();
    if !context.is_packaged() {
        for structure in &used_structs {
            body.push_str(&generate_struct_helpers(context, structure));
        }
    }

    let invoke = iface.methods.iter().find(|m| m.name == "Invoke");
    if iface.generic_piid.is_some() {
        let generic_arg_exprs = iface
            .generic_args
            .iter()
            .map(py_dynwinrt_type)
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(&format!(
            "IID_{} = DynWinRTType.parameterized(WinGUID.parse('{}'), [{}]).iid()\n",
            iface.name, iface.iid, generic_arg_exprs
        ));
    } else if !iface.iid.is_empty() {
        body.push_str(&format!(
            "IID_{} = WinGUID.parse('{}')\n",
            iface.name, iface.iid
        ));
    } else {
        body.push_str(&format!("IID_{} = None\n", iface.name));
    }

    if let Some(invoke) = invoke {
        let param_exprs: Vec<String> = invoke
            .params
            .iter()
            .filter(|p| p.direction == ParamDirection::In)
            .map(|p| py_dynwinrt_type(&p.typ))
            .collect();
        let input_only = !invoke.has_outputs();
        body.push_str(&format!(
            "{}_PARAM_TYPES = {}\n",
            iface.name,
            if input_only {
                format!("[{}]", param_exprs.join(", "))
            } else {
                "None".into()
            }
        ));
    }
    let projection = super::super::implementation::project_delegate(context, iface);
    body.push_str(&projection.support_code);
    body.push_str(&projection.declarations);
    body.push_str(&projection.factory_body);

    let used = collect_identifiers(&body);

    let delegates = super::super::collect_referenced_delegate_names(&iface.methods, context);
    let mut collection_identities = collect_used_generic_identities_from_methods(&iface.methods);
    for delegate in &iface.implementation_metadata.delegates {
        collection_identities.extend(collect_used_generic_identities_from_methods(
            std::slice::from_ref(&delegate.invoke),
        ));
    }
    collection_identities.sort();
    collection_identities.dedup();
    let mut imports = Vec::new();
    for identity in &collection_identities {
        let identity = context.normalize_identity(identity);
        if identity != iface.type_identity() && !delegates.contains(&identity) {
            let module = context.implementation_module(&identity);
            let name = context.projected_name(&identity);
            let reference_name = context.reference_name(&identity);
            let import = if name == reference_name {
                name
            } else {
                format!("{name} as {reference_name}")
            };
            imports.push(format!("from .{module} import {import}  # noqa: F401\n"));
        }
    }
    imports.extend(
        collect_iface_type_imports_by_identity(iface)
            .iter()
            .filter(|reference| {
                let identity = context.normalize_identity(&TypeIdentity::named(
                    match reference.kind {
                        TypeKind::Class => TypeIdentityKind::Class,
                        TypeKind::Interface => TypeIdentityKind::Interface,
                        TypeKind::Enum => TypeIdentityKind::Enum,
                    },
                    reference.namespace.clone(),
                    reference.name.clone(),
                ));
                context.is_known_ref(reference) && !delegates.contains(&identity)
            })
            .map(|reference| {
                format_py_type_import(
                    context,
                    &reference.namespace,
                    &reference.name,
                    reference.kind,
                )
            }),
    );
    let imports = filter_relative_import_lines(imports, &used);
    let mut runtime_used = used.clone();
    if !imports.is_empty() {
        runtime_used.insert("TYPE_CHECKING");
    }

    let mut out = String::new();
    out.push_str(HEADER);
    out.push_str(FUTURE_ANNOTATIONS);
    out.push_str(&filtered_runtime_imports(context, &runtime_used, &[]));
    out.push_str(&format_filtered_from_import(
        "typing",
        &["Protocol".into(), "TypedDict".into()],
        &used,
    ));
    if context.is_packaged() {
        out.push_str(&generate_struct_imports_filtered(
            context,
            &used_structs,
            &used,
        ));
    }
    emit_type_checking_imports(&mut out, imports);
    out.push_str(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::EnumMember;

    #[test]
    fn fixed_delegate_uses_declared_iid() {
        let iface = InterfaceMeta {
            name: "WorkItemHandler".into(),
            iid: "1d1a8b8b-fa66-414f-9cbd-b65fc99d17fa".into(),
            methods: vec![MethodMeta {
                name: "Invoke".into(),
                params: vec![crate::meta::ParamMeta {
                    name: "operation".into(),
                    typ: TypeMeta::AsyncAction,
                    direction: ParamDirection::In,
                }],
                ..Default::default()
            }],
            ..Default::default()
        };

        let code = generate_delegate(&PythonProjectionContext::default(), &iface);
        assert!(code.contains(
            "IID_WorkItemHandler = WinGUID.parse('1d1a8b8b-fa66-414f-9cbd-b65fc99d17fa')"
        ));
        assert!(!code.contains("DynWinRTType.parameterized"));
    }

    #[test]
    fn flags_enum_uses_int_flag() {
        let value = TypeMeta::Enum {
            namespace: "Test".into(),
            name: "Options".into(),
            underlying: Box::new(TypeMeta::U32),
            members: vec![EnumMember {
                name: "First".into(),
                value: 1,
                doc: None,
            }],
            is_flags: true,
            doc: None,
            deprecated: None,
        };

        let code = generate_enum(&PythonProjectionContext::default(), &value).unwrap();
        assert!(code.contains("from enum import IntFlag, KEEP"));
        assert!(code.contains("class Options(IntFlag, boundary=KEEP):"));
    }

    #[test]
    fn interface_projection_exposes_its_target_iid() {
        let iface = InterfaceMeta {
            name: "IWidget".into(),
            namespace: "Contoso".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            ..Default::default()
        };
        let context = PythonProjectionContext::standalone([iface.type_identity()]).unwrap();
        let code = generate_interface(&context, &iface);
        assert!(code.contains("class IWidget(_ImplementableInterfaceBase):"));
        assert!(code.contains("_dynwinrt_interface_iid = IID_IWidget"));
        let runtime = generate_runtime_support_module();
        assert!(runtime.contains("_dynwinrt_interface_type = True"));
        assert!(runtime.contains("@classmethod\n    def from_value(cls, obj: DynWinRTValue):"));
        assert!(runtime.contains("return cls._from_native(obj.cast(iid))"));
        assert!(runtime.contains(
            "_dynwinrt_projected_from_native(\n                cls, args[0], '_set_native', release_redundant=False"
        ));
        let initializer = runtime
            .split("def _set_native(self, obj: DynWinRTValue, *, cache=True, _iid=None, _extra_native=None):\n")
            .nth(1)
            .unwrap()
            .split("    def __init__")
            .next()
            .unwrap();
        let cast = initializer.find("native = obj.cast(iid)").unwrap();
        let cache = initializer.find("_dynwinrt_cache_projected(self)").unwrap();
        assert!(cast < cache, "{initializer}");
        assert!(initializer.contains("self._obj = native"), "{initializer}");
        assert!(!initializer.contains("self._obj = obj\n"), "{initializer}");
    }

    #[test]
    fn interface_without_an_iid_rejects_direct_native_construction() {
        let iface = InterfaceMeta {
            name: "IUnresolved".into(),
            namespace: "Contoso".into(),
            ..Default::default()
        };
        let context = PythonProjectionContext::standalone([iface.type_identity()]).unwrap();
        let code = generate_interface(&context, &iface);
        assert!(code.contains("_dynwinrt_interface_iid = None"));
        assert!(!code.contains("self._obj = obj\n"));
        let runtime = generate_runtime_support_module();
        assert!(
            runtime.contains("raise TypeError('Cannot construct an interface without an IID')")
        );
    }

    #[test]
    fn collection_create_reference_inputs_accept_none() {
        let iface = InterfaceMeta {
            name: "IVector_Widget".into(),
            iid: "913337e9-11a1-4345-a3a2-4e7f956e222d".into(),
            generic_piid: Some("913337e9-11a1-4345-a3a2-4e7f956e222d".into()),
            generic_args: vec![TypeMeta::RuntimeClass {
                namespace: "Contoso".into(),
                name: "Widget".into(),
                default_interface: None,
            }],
            ..Default::default()
        };
        let context = PythonProjectionContext::standalone([
            iface.type_identity(),
            TypeIdentity::named(TypeIdentityKind::Class, "Contoso", "Widget"),
        ])
        .unwrap();
        let code = generate_interface(&context, &iface);

        assert!(code.contains("def create(items: Iterable[WidgetLike | None])"));
        assert!(code.contains("_dynwinrt_new_vector("));
        assert!(code.contains(
            "_dynwinrt_collection_item(item, lambda item: getattr(item, '_obj', item), True, 'collection element')"
        ));
    }

    #[test]
    fn collection_factories_alias_a_colliding_item_helper() {
        let colliding = TypeMeta::RuntimeClass {
            namespace: "Contoso".into(),
            name: "_dynwinrt_collection_item".into(),
            default_interface: None,
        };
        let vector = InterfaceMeta {
            name: "IVector_Collision".into(),
            iid: "913337e9-11a1-4345-a3a2-4e7f956e222d".into(),
            generic_piid: Some("913337e9-11a1-4345-a3a2-4e7f956e222d".into()),
            generic_args: vec![colliding.clone()],
            methods: vec![MethodMeta {
                name: "Append".into(),
                raw_name: "Append".into(),
                vtable_index: 13,
                params: vec![crate::meta::ParamMeta {
                    name: "value".into(),
                    typ: colliding.clone(),
                    direction: ParamDirection::In,
                }],
                collection_inputs: vec![(0, crate::meta::CollectionInputRole::Element)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let map = InterfaceMeta {
            name: "IMap_Collision_Collision".into(),
            iid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
            generic_piid: Some("3c2925fe-8519-45c1-aa79-197b6718c1c1".into()),
            generic_args: vec![colliding.clone(), colliding.clone()],
            methods: vec![MethodMeta {
                name: "Insert".into(),
                raw_name: "Insert".into(),
                vtable_index: 10,
                params: vec![
                    crate::meta::ParamMeta {
                        name: "key".into(),
                        typ: colliding.clone(),
                        direction: ParamDirection::In,
                    },
                    crate::meta::ParamMeta {
                        name: "value".into(),
                        typ: colliding.clone(),
                        direction: ParamDirection::In,
                    },
                ],
                return_type: Some(TypeMeta::Bool),
                collection_inputs: vec![
                    (0, crate::meta::CollectionInputRole::Key),
                    (1, crate::meta::CollectionInputRole::Value),
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        let interfaces = [vector, map];
        let context = PythonProjectionContext::packaged(
            interfaces
                .iter()
                .map(InterfaceMeta::type_identity)
                .chain([colliding.type_identity()]),
        )
        .unwrap();

        for interface in &interfaces {
            let code = generate_interface(&context, interface);
            assert!(
                code.contains("_dynwinrt_collection_item as _dynwinrt_collection_item_2"),
                "{code}"
            );
            assert!(code.contains("def create("), "{code}");
            assert!(code.contains("_dynwinrt_collection_item_2(item,"), "{code}");
            assert!(
                !code.contains("lambda item: _dynwinrt_collection_item(item,"),
                "{code}"
            );
        }
    }

    #[test]
    fn map_factory_key_nullability_follows_the_declared_key_type() {
        let reference_key = TypeMeta::Interface {
            namespace: "Windows.Foundation".into(),
            name: "IStringable".into(),
            iid: "96369f54-8eb6-48f0-abce-c1b211e627c3".into(),
        };
        let iface = |key| InterfaceMeta {
            name: "IMap_Key_Object".into(),
            iid: "3c2925fe-8519-45c1-aa79-197b6718c1c1".into(),
            generic_piid: Some("3c2925fe-8519-45c1-aa79-197b6718c1c1".into()),
            generic_args: vec![key, TypeMeta::Object],
            ..Default::default()
        };
        let context = PythonProjectionContext::default();

        let reference = generate_interface(&context, &iface(reference_key));
        let create = reference
            .lines()
            .find(|line| line.contains("def create(items: _DynWinRTMapping["))
            .expect("map factory");
        assert!(
            create.contains("None"),
            "reference-key map factory must accept None: {create}"
        );
        assert!(reference.contains("_dynwinrt_new_map("));
        assert!(reference.contains("True, 'map key'"));
        assert!(reference.contains("True, 'map value'"));

        for key in [TypeMeta::String, TypeMeta::Guid] {
            let generated = generate_interface(&context, &iface(key));
            assert!(generated.contains("def create(items: Mapping["));
            assert!(generated.contains("False, 'map key'"));
            assert!(!generated.contains("Mapping[str | None"));
            assert!(!generated.contains("Mapping[UUID | None"));
        }
    }
}
