// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python runtime class generation.

use super::imports::{
    collect_identifiers, emit_type_checking_imports, filter_relative_import_lines,
    format_filtered_from_import, format_py_type_import,
};
use super::structs::{generate_struct_helpers, generate_struct_imports_filtered};
use super::*;
use crate::codegen::winrt::extensions::winui::{self, WinUiAbiType};
use crate::codegen::winrt::python::collections::{
    CollectionInputContract, CollectionKind, class_interface, interface_kind,
    map_iterable_identity, non_null_json_collection, runtime_mixin, stock_json_class_contract,
};
use crate::codegen::winrt::python::member_plan::{
    ClassMemberPlan, ClassMixins, ISTRINGABLE_IID, PlannedMember, ScopePlan,
    class_instance_interfaces, interface_member_plan,
};
use crate::meta::{ConstructorKind, ParamMeta};
use crate::types::{TypeIdentity, TypeIdentityKind};

fn project_winui_abi_types(types: &[WinUiAbiType]) -> String {
    types
        .iter()
        .map(|typ| match typ {
            WinUiAbiType::Object => "DynWinRTType.object()",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn interface_symbol(context: &PythonProjectionContext, interface: &InterfaceMeta) -> String {
    context.reference_name(&interface.type_identity())
}

fn is_shared_standalone_interface(
    context: &PythonProjectionContext,
    iface: &InterfaceMeta,
    shared_iids: &HashSet<String>,
) -> bool {
    iface.generic_piid.is_none()
        && !iface.iid.is_empty()
        && shared_iids.contains(&iface.iid)
        && context.is_known_type(&TypeMeta::Interface {
            namespace: iface.namespace.clone(),
            name: iface.name.clone(),
            iid: iface.iid.clone(),
        })
}

/// Generate a Python file for a single RuntimeClass.
pub fn generate_class<'a>(
    context: &PythonProjectionContext,
    class: &'a ClassMeta,
    shared_iids: &HashSet<String>,
) -> String {
    let used_structs = collect_used_structs_from_class_and_callbacks(class);
    let context = context.for_class_module(class, &used_structs);
    let context = context.as_ref();
    let plan = ClassMemberPlan::new(class, context);
    generate_class_with_plan(
        context,
        class,
        shared_iids,
        &used_structs,
        &plan,
        &ClassMixins::default(),
    )
}

pub(crate) fn generate_class_with_plan<'a>(
    context: &PythonProjectionContext,
    class: &'a ClassMeta,
    shared_iids: &HashSet<String>,
    used_structs: &[TypeMeta],
    plan: &ClassMemberPlan<'a>,
    mixins: &ClassMixins,
) -> String {
    let collection_iface = class_interface(class);
    let collection_kind = collection_iface.and_then(interface_kind);
    let input_contract = CollectionInputContract::for_class(class);
    let non_null_json = collection_iface
        .zip(collection_kind)
        .and_then(|(iface, kind)| non_null_json_collection(kind, &iface.generic_args));
    let winui_bootstrap = winui::resolve_application_bootstrap_with(class, |ns, name| {
        context.has_named_type(ns, name)
    });
    let collection_uses_default = collection_iface.is_some_and(|collection_iface| {
        class
            .default_interface
            .as_ref()
            .is_some_and(|default_iface| {
                default_iface.type_identity() == collection_iface.type_identity()
            })
    });
    let collection_obj_expr = if collection_uses_default {
        "self._obj"
    } else {
        "self._collection_obj"
    };
    let projectable = super::super::has_projectable_default_interface(class);
    let native_projectable = super::super::has_native_projector(class);
    let ctor_candidates = build_ctor_candidates(context, class, &plan.statics);
    let has_composable_ctor = ctor_candidates
        .iter()
        .any(|candidate| candidate.composed_call_expr.is_some());
    let has_xaml_registration = has_composable_ctor
        && class
            .default_interface
            .as_ref()
            .is_some_and(|interface| !interface.iid.is_empty());
    let is_buffer = crate::codegen::winrt::is_buffer_class(&class.namespace, &class.name);
    let is_memory_buffer =
        native_projectable && crate::codegen::winrt::class_implements_memory_buffer(class);
    let has_buffer_protocol = is_buffer || is_memory_buffer;

    let mut collection_mixins = class
        .default_interface
        .iter()
        .chain(class.required_interfaces.iter())
        .filter_map(interface_kind)
        .filter_map(runtime_mixin)
        .collect::<Vec<_>>();
    collection_mixins.sort_unstable();
    collection_mixins.dedup();

    // Collect delegate names and known imported types upfront so inline
    // required-interface wrappers are only emitted when no standalone module exists.
    let mut delegate_names = HashSet::new();
    let mut runtime_delegate_names = HashSet::new();
    let mut callable_delegate_names = HashSet::new();
    for iface in class.all_interfaces().chain(
        has_composable_ctor
            .then_some(class.overridable_interfaces.iter())
            .into_iter()
            .flatten(),
    ) {
        delegate_names.extend(super::super::collect_referenced_delegate_names(
            &iface.methods,
            context,
        ));
        runtime_delegate_names.extend(super::super::collect_runtime_delegate_names(
            &iface.methods,
            context,
        ));
        callable_delegate_names.extend(super::super::collect_callable_delegate_names(
            &iface.methods,
            &iface.generic_args,
            context,
        ));
    }

    let mut declared_iids = HashSet::new();
    let mut imported_names: HashSet<String> = HashSet::new();
    let collection_identities = collect_used_generic_identities_from_class(class);
    for identity in &collection_identities {
        let identity = context.normalize_identity(identity);
        if !delegate_names.contains(&identity) {
            imported_names.insert(context.reference_name(&identity));
        }
    }
    let class_type_imports =
        crate::codegen::winrt::shared::imports::collect_class_type_imports_by_identity(class);
    for r in &class_type_imports {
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
            let reference_name = context.reference_name(&identity);
            imported_names.insert(reference_name.clone());
            if r.kind == TypeKind::Interface {
                imported_names.insert(format!("IID_{reference_name}"));
            }
        }
    }

    // Shared views and registrations stay lazy even when the class installs
    // descriptors from the same module. No slot is bound on import.
    let mut shared_reused_ifaces: HashSet<TypeIdentity> = HashSet::new();
    let mut lazy_shared_attrs: Vec<(String, String, String)> = Vec::new();
    for req_iface in &class.required_interfaces {
        if is_shared_standalone_interface(context, req_iface, shared_iids) {
            let identity = req_iface.type_identity();
            let symbol = interface_symbol(context, req_iface);
            if shared_reused_ifaces.insert(identity.clone()) {
                lazy_shared_attrs.push((
                    symbol.clone(),
                    context.implementation_module(&identity),
                    context.projected_name(&identity),
                ));
                imported_names.insert(symbol);
            }
        }
    }
    lazy_shared_attrs.sort();
    lazy_shared_attrs.dedup();

    let mut body = String::new();
    body.push_str(&super::super::collections::protocol_helper_typevars(
        &plan.instance.collection_helpers,
        context,
        input_contract,
    ));

    // IID constants for interfaces not imported at runtime from a shared module.
    let all_class_ifaces: Vec<&InterfaceMeta> = class
        .all_interfaces()
        .chain(class.overridable_interfaces.iter())
        .collect();
    for iface in &all_class_ifaces {
        let iid_name = format!("IID_{}", interface_symbol(context, iface));
        if declared_iids.insert(iid_name.clone()) {
            if let Some(iid_expr) = py_interface_iid_expr(iface) {
                body.push_str(&format!("{} = {}\n", iid_name, iid_expr));
            }
        }
    }
    let mut argument_iids = Vec::new();
    for iface in &all_class_ifaces {
        for method in &iface.methods {
            for parameter in get_in_params(method) {
                py_collect_argument_iid_consts(&parameter.typ, &mut argument_iids);
            }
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

    // Interface registrations — reuse standalone lazy slot accessors for shared interfaces.
    let mut lazy_reg_entries: Vec<(String, String)> = Vec::new();
    let mut seen_lazy_regs: HashSet<String> = HashSet::new();
    for iface in class.all_interfaces() {
        let symbol = interface_symbol(context, iface);
        let reg_var = context.registration_symbol(iface);
        let reg_base = py_interface_reg_base(&reg_var);
        let method_fn = py_interface_method_fn(&reg_var);
        let is_reused_shared = shared_reused_ifaces.contains(&iface.type_identity())
            || (class
                .default_interface
                .as_ref()
                .is_some_and(|default_iface| std::ptr::eq(default_iface, iface))
                && is_shared_standalone_interface(context, iface, shared_iids));
        if is_reused_shared {
            let identity = iface.type_identity();
            let projected_name = context.projected_name(&identity);
            let impl_module = context.implementation_module(&identity);
            let slots_var = format!("_s_{reg_base}");
            let make_shared =
                context.support_symbol_reference(PythonSupportSymbol::MakeSharedSlotGetter);
            let max_slot = iface.methods.iter().map(|m| m.vtable_index).max();
            let use_dense_list = py_interface_uses_dense_list(iface);
            let runtime_sym = py_runtime_symbol(context, &identity, &projected_name);
            if seen_lazy_regs.insert(reg_var.clone()) {
                lazy_reg_entries.push((
                    reg_var.clone(),
                    format!("lambda: {runtime_sym}._dynwinrt_interface_reg"),
                ));
            }
            if let Some(max_slot) = max_slot.filter(|_| use_dense_list) {
                body.push_str(&format!("{slots_var} = [None] * {}\n", max_slot + 1));
                body.push_str(&format!(
                    "{method_fn} = {make_shared}({slots_var}, '{impl_module}', '{projected_name}')\n\n"
                ));
            } else {
                body.push_str(&format!(
                    "{method_fn} = {make_shared}(None, '{impl_module}', '{projected_name}')\n\n"
                ));
            }
        } else {
            if seen_lazy_regs.insert(reg_var.clone()) {
                lazy_reg_entries.push((reg_var.clone(), py_interface_get_fn(&reg_var)));
            }
            let bind_factory = class
                .static_interfaces
                .iter()
                .any(|i| std::ptr::eq(i, iface))
                || (class
                    .factory_interfaces
                    .iter()
                    .any(|i| std::ptr::eq(i, iface))
                    && !super::super::method::is_composition_factory(class, iface));
            body.push_str(&py_generate_interface_registration(
                iface,
                &reg_var,
                &symbol,
                context,
                bind_factory.then_some(&class.full_name),
            ));
            body.push('\n');
        }
    }

    // Overridable interface projections (registrations, override specs, and base methods).
    let class_name_str = context.class_name(class);
    let mut override_projections = Vec::new();
    let mut supported_override_names = Vec::new();
    let mut seen_supported_override_names = HashSet::new();
    if has_composable_ctor {
        for (iface_index, iface) in class.overridable_interfaces.iter().enumerate() {
            let symbol = interface_symbol(context, iface);
            let reg_var = context.registration_symbol(iface);
            let iid_var = format!("IID_{symbol}");
            if let Ok(projection) = super::super::implementation::project_overridable_interface(
                context,
                iface,
                iface_index,
                &reg_var,
                &iid_var,
                &class_name_str,
            ) {
                body.push_str(&projection.registration_code);
                body.push('\n');
                for method in &projection.methods {
                    if seen_supported_override_names.insert(method.method_name.clone()) {
                        supported_override_names.push(method.method_name.clone());
                    }
                }
                override_projections.push((iface_index, projection));
            }
        }
        supported_override_names.sort();
        supported_override_names.dedup();
    }

    // Struct helpers
    if !context.is_packaged() {
        for s in used_structs {
            body.push_str(&generate_struct_helpers(context, s));
            body.push('\n');
        }
    }

    // Override helper functions and lazy override spec/plan tables.
    if has_composable_ctor && !override_projections.is_empty() {
        for (iface_index, projection) in &override_projections {
            body.push_str(&projection.support_code);
            body.push_str(&format!(
                "_dynwinrt_override_spec_{iface_index} = {}\n\
                 _dynwinrt_override_plan_{iface_index} = [None]\n",
                projection.spec_expr
            ));
        }
        let entries = override_projections
            .iter()
            .map(|(iface_index, _)| {
                format!(
                    "(_dynwinrt_override_spec_{iface_index}, _dynwinrt_override_plan_{iface_index})"
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        body.push_str(&format!("_dynwinrt_override_specs = ({entries},)\n"));
    }

    // Class declaration
    let mut bases = Vec::new();
    if let Some(mixin) = collection_kind.and_then(runtime_mixin) {
        bases.push(mixin.to_string());
    }
    if has_buffer_protocol {
        bases.push("_DynWinRTBufferBase".to_string());
    }
    if native_projectable {
        let base_sym = if projectable || !class.required_interfaces.is_empty() {
            PythonSupportSymbol::RuntimeClassBase
        } else {
            PythonSupportSymbol::ProjectedBase
        };
        bases.push(context.support_symbol_reference(base_sym).to_string());
    }
    let class_dep = super::super::shared::py_deprecated_decorator(
        context,
        "",
        class.deprecated.as_deref(),
        None,
    );
    if bases.is_empty() {
        body.push_str(&format!(
            "\n{class_dep}class {}:\n",
            context.class_name(class)
        ));
    } else {
        body.push_str(&format!(
            "\n{class_dep}class {}({}):\n",
            context.class_name(class),
            bases.join(", ")
        ));
    }
    if context.emit_runtime_xml_docs() {
        let doc = crate::codegen::winrt::shared::docs::DocText {
            summary: class.doc.as_deref(),
            deprecated: class.deprecated.as_deref(),
            ..Default::default()
        };
        body.push_str(&crate::codegen::winrt::python::docs::format_pydoc(
            &doc, "    ",
        ));
    }
    if projectable {
        body.push_str("    _dynwinrt_runtime_class_type = True\n");
    } else if native_projectable {
        body.push_str("    _dynwinrt_projectable_class_type = True\n");
    }
    if native_projectable {
        body.push_str(&format!(
            "    _dynwinrt_full_name = '{}'\n",
            class.full_name
        ));
        if !class.ancestor_classes.is_empty() {
            let ancestors = class
                .ancestor_classes
                .iter()
                .map(|ancestor| format!("'{}.{}'", ancestor.namespace, ancestor.name))
                .collect::<Vec<_>>()
                .join(", ");
            body.push_str(&format!("    _dynwinrt_ancestors = ({ancestors},)\n"));
        }
        if let Some(default_iface) = &class.default_interface
            && !default_iface.iid.is_empty()
        {
            let symbol = interface_symbol(context, default_iface);
            body.push_str(&format!("    _dynwinrt_default_iid = IID_{symbol}\n"));
        }
        if let Some(collection_iface) = collection_iface
            && !collection_uses_default
        {
            let symbol = interface_symbol(context, collection_iface);
            body.push_str(&format!("    _dynwinrt_collection_iid = IID_{symbol}\n"));
        }
        if class
            .required_interfaces
            .iter()
            .any(|iface| iface.iid == "30d5a829-7fa4-4026-83bb-d75bae4ea99e")
        {
            body.push_str("    _dynwinrt_closable = True\n");
        }
    }
    if let Some(contract) = non_null_json {
        body.push_str(&format!(
            "    _dynwinrt_non_null_collection_contract = (WinGUID.parse('{}'), '{}')\n",
            contract.class_iid, contract.class_name
        ));
    }
    if matches!(
        collection_kind,
        Some(CollectionKind::Mapping | CollectionKind::MutableMapping)
    ) && let Some(collection_iface) = collection_iface
    {
        let symbol = interface_symbol(context, collection_iface);
        let dispatch = if collection_uses_default {
            "_obj"
        } else {
            "_collection_obj"
        };
        emit_map_dispatch(&mut body, &format!("IID_{symbol}"), dispatch);
    }
    if let (Some(kind), Some(collection_iface)) = (collection_kind, collection_iface) {
        let args = super::super::collections::projected_collection_args(collection_iface);
        emit_collection_types(&mut body, kind, &args);
    }

    body.push_str(&generate_python_constructor(
        context,
        class,
        &plan.statics,
        &supported_override_names,
        !override_projections.is_empty(),
    ));

    if is_buffer {
        body.push_str(
            "    @staticmethod\n\
             \x20   def from_bytes(data: bytes | bytearray | memoryview) -> 'Buffer':\n\
             \x20       \"\"\"Create an owned IBuffer by copying bytes, bytearray, or memoryview data.\"\"\"\n\
             \x20       return Buffer._from_native(DynWinRTValue.from_bytes(data))\n\n\
             \x20   def to_bytes(self) -> bytes:\n\
             \x20       \"\"\"Copy the initialized IBuffer data into a new bytes object.\"\"\"\n\
             \x20       return self._obj.to_bytes()\n\n",
        );
    }

    // Keep explicit factory access for composition and existing callers.
    let cached_factory = context.support_symbol_reference(PythonSupportSymbol::CachedFactory);
    let mut declared: HashSet<String> = HashSet::new();
    for iface in &class.factory_interfaces {
        let symbol = interface_symbol(context, iface);
        let key = format!("f_{symbol}");
        if !iface.iid.is_empty() && declared.insert(key.clone()) {
            body.push_str("    @staticmethod\n");
            body.push_str(&format!("    def _get_{}():\n", key));
            body.push_str(&format!(
                "        return {cached_factory}('{full}', IID_{iface})\n",
                iface = symbol,
                full = class.full_name,
            ));
            body.push('\n');
        }
    }
    for iface in &class.static_interfaces {
        let symbol = interface_symbol(context, iface);
        let key = format!("s_{symbol}");
        if !iface.iid.is_empty() && declared.insert(key.clone()) {
            body.push_str("    @staticmethod\n");
            body.push_str(&format!("    def _get_{}():\n", key));
            body.push_str(&format!(
                "        return {cached_factory}('{full}', IID_{iface})\n",
                iface = symbol,
                full = class.full_name,
            ));
            body.push('\n');
        }
    }

    // Default constructor
    if class.has_default_activation() {
        let has_create_factory = class.factory_interfaces.iter().any(|iface| {
            iface.methods.iter().any(|m| {
                let snake = to_snake_case(&m.name);
                snake == "create" || snake.starts_with("create")
            })
        });
        let ctor_name = default_constructor_name(has_create_factory);
        body.push_str("    @staticmethod\n");
        body.push_str(&format!(
            "    def {}() -> '{}':\n",
            ctor_name,
            context.class_name(class)
        ));
        body.push_str(&format!(
            "        return {}._from_native({}('{}'))\n",
            context.class_name(class),
            context.support_symbol_reference(PythonSupportSymbol::ActivateInstance),
            class.full_name
        ));
        body.push('\n');
    }

    let static_overload = |iface: &'a InterfaceMeta, method: &'a MethodMeta| StaticOverload {
        class,
        iface,
        method,
        kind: if class
            .factory_interfaces
            .iter()
            .any(|factory| std::ptr::eq(factory, iface))
        {
            StaticOverloadKind::Factory
        } else {
            StaticOverloadKind::Static
        },
    };
    let static_members = class
        .factory_interfaces
        .iter()
        .chain(class.static_interfaces.iter())
        .flat_map(|iface| iface.methods.iter().map(move |method| (iface, method)));
    for member in plan.statics.members(static_members) {
        body.push('\n');
        body.push_str(&match member {
            PlannedMember::Accessor(iface, method) => {
                generate_static_accessor(&static_overload(iface, method), context)
            }
            PlannedMember::Group(group) => generate_static_method_group(
                group,
                |candidate| static_overload(candidate.interface, candidate.method),
                context,
            ),
        });
    }
    let static_aliases = generate_static_compatibility_aliases(
        &plan.statics,
        |candidate| static_overload(candidate.interface, candidate.method),
        context,
    );
    if !static_aliases.is_empty() {
        body.push('\n');
        body.push_str(&static_aliases);
    }

    // Composable factories commonly expose a no-argument `CreateInstance`
    // method. Add an ergonomic `create()` alias when there is no default
    // constructor and no explicit `create` factory of any arity.
    let has_explicit_create_factory = class.factory_interfaces.iter().any(|iface| {
        iface
            .methods
            .iter()
            .any(|m| to_snake_case(&m.name) == "create")
    });
    if !class.has_default_activation() && !has_explicit_create_factory {
        let create_instance_no_args = class.factory_interfaces.iter().any(|iface| {
            class.is_public_constructor_factory(iface)
                && iface.methods.iter().any(|method| {
                    method.name == "CreateInstance"
                        && method_constructs_class(method, class)
                        && crate::codegen::winrt::shared::imports::get_in_params(method).is_empty()
                })
        });
        if create_instance_no_args {
            body.push('\n');
            body.push_str("    @staticmethod\n");
            body.push_str(&format!(
                "    def create() -> '{}':\n",
                context.class_name(class)
            ));
            body.push_str(&format!(
                "        \"\"\"Create a new `{}` instance. Alias for `create_instance()`.\"\"\"\n",
                context.class_name(class)
            ));
            body.push_str(&format!(
                "        return {}.create_instance()\n",
                context.class_name(class)
            ));
        }
    }

    if let Some(bootstrap) = winui_bootstrap {
        let spec = bootstrap.spec;
        let metadata_provider = spec.metadata_provider;
        let controls_resources = spec.controls_resources;
        let resource_manager = spec.resource_manager;
        let callback_types = project_winui_abi_types(spec.launched_callback_params);
        let metadata_module = context.implementation_module_for_named(
            TypeIdentityKind::Class,
            metadata_provider.namespace,
            metadata_provider.name,
        );
        let resources_module = context.implementation_module_for_named(
            TypeIdentityKind::Class,
            controls_resources.namespace,
            controls_resources.name,
        );
        let resource_manager_module = context.implementation_module_for_named(
            TypeIdentityKind::Class,
            resource_manager.namespace,
            resource_manager.name,
        );
        let metadata_provider = metadata_provider.name;
        let controls_resources = controls_resources.name;
        let resource_manager = resource_manager.name;

        body.push('\n');
        body.push_str("    @staticmethod\n");
        body.push_str(&format!(
            "    def create_with_metadata_provider(metadata_provider: '{metadata_provider}', on_launched: Callable[[], object] | None = None) -> '{}':\n",
            context.class_name(class),
        ));
        body.push_str(
            "        \"\"\"Compose a WinUI `Application` that exposes the supplied XAML metadata provider.\n\
             `on_launched` is invoked from `Application.OnLaunched`, when XAML resources\n\
             and windows can be initialized.\"\"\"\n",
        );
        body.push_str("        _launched = None\n");
        body.push_str("        if on_launched is not None:\n");
        body.push_str(&format!(
            "            _launched = _dynwinrt_create_delegate(WinGUID.parse('{callback_iid}'), [{callback_types}], lambda _args: on_launched()).to_value()\n",
            callback_iid = spec.launched_callback_iid,
        ));
        body.push_str(&format!(
            "        return {}._from_native(DynWinRTValue.create_xaml_application(getattr(metadata_provider, '_obj', metadata_provider), _launched))\n",
            context.class_name(class)
        ));

        body.push('\n');
        body.push_str("    @staticmethod\n");
        body.push_str(&format!(
            "    def create(on_launched: Callable[[], object] | None = None) -> '{}':\n",
            context.class_name(class)
        ));
        body.push_str(
            "        \"\"\"Compose a WinUI `Application`, install WinUI's default Fluent resources,\n\
             and optionally configure unpackaged resource resolution before running `on_launched`.\"\"\"\n",
        );
        body.push_str(&format!(
            "        _provider = _dynwinrt_symbol('{metadata_module}', '{metadata_provider}').create()\n",
        ));
        body.push_str("        _resources_initialized = [False]\n");
        body.push_str("        def _on_launched_wrapped(_args):\n");
        body.push_str(&format!(
            "            _app = {}.get_current()\n",
            context.class_name(class)
        ));
        body.push_str("            if _app is None:\n");
        body.push_str(
            "                raise RuntimeError('WinUI Application.current is unavailable during on_launched')\n",
        );
        body.push_str("            if not _resources_initialized[0]:\n");
        body.push_str(&format!(
            "                _app.resources.merged_dictionaries.append(_dynwinrt_symbol('{resources_module}', '{controls_resources}').create())\n",
        ));
        body.push_str("                _resources_initialized[0] = True\n");
        body.push_str("            if on_launched is not None:\n");
        body.push_str("                on_launched()\n");
        body.push_str(&format!(
            "        _launched = _dynwinrt_create_delegate(WinGUID.parse('{callback_iid}'), [{callback_types}], _on_launched_wrapped).to_value()\n",
            callback_iid = spec.launched_callback_iid,
        ));
        body.push_str(&format!(
            "        _app = {}._from_native(DynWinRTValue.create_xaml_application(getattr(_provider, '_obj', _provider), _launched))\n",
            context.class_name(class)
        ));
        if bootstrap.supports_unpackaged_resources {
            body.push_str(
                "        from dynwinrt import has_package_identity, get_winappsdk_resource_pri_path\n",
            );
            body.push_str("        if not has_package_identity():\n");
            body.push_str(&format!(
                "            _resource_manager = _dynwinrt_symbol('{resource_manager_module}', '{resource_manager}').create_instance(get_winappsdk_resource_pri_path())\n",
            ));
            body.push_str("            def _on_resource_manager_requested(_sender, args):\n");
            body.push_str("                if args is None:\n");
            body.push_str(
                "                    raise RuntimeError('WinUI ResourceManagerRequested did not supply event arguments')\n",
            );
            body.push_str("                args.custom_resource_manager = _resource_manager\n");
            body.push_str(
                "            _app.on_resource_manager_requested(_on_resource_manager_requested)\n",
            );
        }
        body.push_str("        return _app\n");
    }

    let instance_ifaces = class_instance_interfaces(class).collect::<Vec<_>>();
    let property_getters = instance_ifaces
        .iter()
        .flat_map(|iface| iface.methods.iter())
        .filter(|method| method.is_property_getter)
        .filter_map(|method| method.name.strip_prefix("get_"))
        .map(str::to_string)
        .collect::<HashSet<_>>();
    let instance_overload = |iface: &'a InterfaceMeta, method: &'a MethodMeta| {
        let (obj_expr, cast_iid_expr) = if collection_iface
            .is_some_and(|collection| collection.type_identity() == iface.type_identity())
        {
            (collection_obj_expr.to_string(), None)
        } else if class
            .default_interface
            .as_ref()
            .is_some_and(|default_iface| default_iface.type_identity() == iface.type_identity())
        {
            ("self._obj".to_string(), None)
        } else {
            (
                "self._obj".to_string(),
                Some(format!("IID_{}", interface_symbol(context, iface))),
            )
        };
        InstanceOverload {
            method_accessor: SlotAccessor::for_local(iface, &context.registration_symbol(iface)),
            obj_expr,
            cast_iid_expr,
            method,
            sibling_methods: Some(iface.methods.as_slice()),
            property_has_getter: !method.is_property_setter
                || method
                    .name
                    .strip_prefix("put_")
                    .is_some_and(|suffix| property_getters.contains(suffix)),
            input_contract,
        }
    };
    // Python evaluates decorators while building the class. Emit every getter
    // before any cross-interface setter that references it.
    let mut instance_members = Vec::new();
    for setter_phase in [false, true] {
        for iface in &instance_ifaces {
            instance_members.extend(
                reorder_getters_before_setters(&iface.methods)
                    .into_iter()
                    .filter(|method| method.is_property_setter == setter_phase)
                    .map(|method| (*iface, method)),
            );
        }
    }
    for member in plan.instance.members(instance_members) {
        if mixins.delegates(&member) {
            continue;
        }
        body.push('\n');
        body.push_str(&match member {
            PlannedMember::Accessor(iface, method) => {
                generate_instance_accessor(&instance_overload(iface, method), context)
            }
            PlannedMember::Group(group) => generate_instance_method_group(
                group,
                |candidate| instance_overload(candidate.interface, candidate.method),
                context,
            ),
        });
    }
    let instance_aliases = generate_instance_compatibility_aliases(
        &plan.instance,
        |candidate| instance_overload(candidate.interface, candidate.method),
        context,
    );
    if !instance_aliases.is_empty() {
        body.push('\n');
        body.push_str(&instance_aliases);
    }

    if matches!(
        collection_kind,
        Some(CollectionKind::Mapping | CollectionKind::MutableMapping)
    ) && let Some(iterable_identity) =
        collection_iface.and_then(|iface| map_iterable_identity(&iface.generic_args))
    {
        let iterable_name = context.projected_name(&iterable_identity);
        body.push('\n');
        body.push_str("    def _iter_pairs(self):\n");
        body.push_str(&format!(
            "        return iter({}({}))\n",
            py_runtime_symbol(context, &iterable_identity, &iterable_name),
            collection_obj_expr
        ));
    }

    if let Some(iface) = collection_iface {
        body.push_str(&super::super::collections::protocol_helper_methods(
            iface,
            &plan.instance.collection_helpers,
            &context.class_name(class),
            context,
            super::super::nullability::AnnotationSurface::Runtime,
            input_contract,
            4,
        ));
    }

    // Auto-generate close() if class implements IClosable
    const ICLOSABLE_IID: &str = "30d5a829-7fa4-4026-83bb-d75bae4ea99e";
    if class
        .required_interfaces
        .iter()
        .any(|ri| ri.iid == ICLOSABLE_IID)
    {
        body.push_str(&generate_closable_methods(context, true));
    }

    // IStringable → __str__ / __repr__ delegates to the runtime IStringable.
    if class.name != "IStringable"
        && let Some(stringable) = class
            .required_interfaces
            .iter()
            .find(|ri| ri.iid == ISTRINGABLE_IID)
    {
        let stringable_symbol = interface_symbol(context, stringable);
        let stringable_slot =
            SlotAccessor::for_local(stringable, &context.registration_symbol(stringable)).call(6);
        body.push('\n');
        body.push_str("    def __str__(self) -> str:\n");
        body.push_str(&format!(
            "        return {stringable_slot}.get_string_on_iid(self._obj, IID_{stringable_symbol})\n",
        ));
        body.push('\n');
        body.push_str("    def __repr__(self) -> str:\n");
        body.push_str("        return f'{type(self).__name__}({self.__str__()!r})'\n");
    }

    // Overridable base methods (`super().method(...)` -> `inner` via `cast_base`).
    if has_composable_ctor && !override_projections.is_empty() {
        let mut emitted_base_overrides = HashSet::new();
        for (_, projection) in &override_projections {
            for method in &projection.methods {
                if plan.instance.has_defined_name(&method.method_name)
                    || plan.statics.has_defined_name(&method.method_name)
                    || !emitted_base_overrides.insert(method.method_name.clone())
                {
                    continue;
                }
                body.push('\n');
                body.push_str(&method.base_method_body);
            }
        }
    }

    // .as_interface() is inherited from _ProjectedBase when native_projectable.
    if !native_projectable
        && (super::super::has_projectable_default_interface(class)
            || !class.required_interfaces.is_empty())
    {
        body.push('\n');
        body.push_str(&as_interface_method(context));
    }

    if winui::is_dispatcher_queue(class) {
        body.push_str(
            r#"

    async def enqueue_async(self, callback, *args, **kwargs):
        loop = asyncio.get_running_loop()
        future = loop.create_future()

        def complete(result=None, error=None):
            if future.done():
                return
            if error is None:
                future.set_result(result)
            else:
                future.set_exception(error)

        def post_complete(result=None, error=None):
            try:
                loop.call_soon_threadsafe(complete, result, error)
            except RuntimeError:
                pass

        def invoke():
            try:
                result = callback(*args, **kwargs)
            except BaseException as error:
                post_complete(None, error)
            else:
                post_complete(result, None)

        if not self.try_enqueue(invoke):
            raise RuntimeError('DispatcherQueue rejected the callback.')
        return await future

    async def enqueue_with_priority_async(self, priority, callback, *args, **kwargs):
        loop = asyncio.get_running_loop()
        future = loop.create_future()

        def complete(result=None, error=None):
            if future.done():
                return
            if error is None:
                future.set_result(result)
            else:
                future.set_exception(error)

        def post_complete(result=None, error=None):
            try:
                loop.call_soon_threadsafe(complete, result, error)
            except RuntimeError:
                pass

        def invoke():
            try:
                result = callback(*args, **kwargs)
            except BaseException as error:
                post_complete(None, error)
            else:
                post_complete(result, None)

        if not self.try_enqueue_with_priority(priority, invoke):
            raise RuntimeError('DispatcherQueue rejected the callback.')
        return await future
"#,
        );
    }

    if !mixins.sources.is_empty() {
        let install = context.support_symbol_reference(PythonSupportSymbol::InstallInterfaceMixins);
        body.push_str(&format!("\n{install}({class_name_str},\n"));
        for (module, names) in &mixins.sources {
            body.push_str(&format!("    ('{module}', '{}'),\n", names.join(" ")));
        }
        body.push_str(")\n");
    }

    // Generate inline wrapper classes for required interfaces (non-default)
    // that do not have a shared standalone module.
    let iface_base = context.support_symbol_reference(PythonSupportSymbol::InterfaceBase);
    let mut has_inline_buffer_iface = false;
    for req_iface in &class.required_interfaces {
        if req_iface.iid.is_empty() {
            continue;
        }
        let symbol = interface_symbol(context, req_iface);
        if imported_names.contains(&symbol) {
            continue;
        }
        let reg_var = context.registration_symbol(req_iface);
        let req_has_buffer = crate::codegen::winrt::is_ibuffer_interface(
            &req_iface.namespace,
            &req_iface.name,
            &req_iface.iid,
        ) || crate::codegen::winrt::is_memory_buffer_interface(
            &req_iface.namespace,
            &req_iface.name,
            &req_iface.iid,
        );
        body.push('\n');
        let mut req_bases = Vec::new();
        if let Some(mixin) = interface_kind(req_iface).and_then(runtime_mixin) {
            req_bases.push(mixin.to_string());
        }
        if req_has_buffer {
            has_inline_buffer_iface = true;
            req_bases.push("_DynWinRTBufferBase".to_string());
        }
        req_bases.push(iface_base.to_string());
        body.push_str(&format!("\nclass {symbol}({}):\n", req_bases.join(", ")));
        body.push_str("    _dynwinrt_interface_type = True\n");
        body.push_str(&format!(
            "    _dynwinrt_full_name = '{}.{}'\n",
            req_iface.namespace, req_iface.name
        ));
        body.push_str(&format!("    _dynwinrt_interface_iid = IID_{symbol}\n"));
        if let Some(contract) = interface_kind(req_iface)
            .and_then(|kind| non_null_json_collection(kind, &req_iface.generic_args))
        {
            body.push_str(&format!(
                "    _dynwinrt_non_null_collection_contract = (WinGUID.parse('{}'), '{}')\n",
                contract.class_iid, contract.class_name
            ));
        }
        if matches!(
            interface_kind(req_iface),
            Some(CollectionKind::Mapping | CollectionKind::MutableMapping)
        ) {
            emit_map_dispatch(&mut body, &format!("IID_{symbol}"), "_obj");
        }
        if let Some(kind) = interface_kind(req_iface) {
            let args = super::super::collections::projected_collection_args(req_iface);
            emit_collection_types(&mut body, kind, &args);
        }
        let iface_plan = interface_member_plan(req_iface, context);
        let method_accessor = SlotAccessor::for_local(req_iface, &reg_var);
        let overload = |method: &'a MethodMeta| InstanceOverload {
            method_accessor: method_accessor.clone(),
            obj_expr: "self._obj".into(),
            cast_iid_expr: None,
            method,
            sibling_methods: Some(req_iface.methods.as_slice()),
            property_has_getter: !method.is_property_setter
                || method.name.strip_prefix("put_").is_some_and(|suffix| {
                    req_iface
                        .methods
                        .iter()
                        .any(|candidate| candidate.name == format!("get_{suffix}"))
                }),
            input_contract: CollectionInputContract::General,
        };
        let members = reorder_getters_before_setters(&req_iface.methods)
            .into_iter()
            .map(|method| (req_iface, method));
        for member in iface_plan.members(members) {
            body.push('\n');
            body.push_str(&match member {
                PlannedMember::Accessor(_, method) => {
                    generate_instance_accessor(&overload(method), context)
                }
                PlannedMember::Group(group) => generate_instance_method_group(
                    group,
                    |candidate| overload(candidate.method),
                    context,
                ),
            });
        }
        let aliases = generate_instance_compatibility_aliases(
            &iface_plan,
            |candidate| overload(candidate.method),
            context,
        );
        if !aliases.is_empty() {
            body.push('\n');
            body.push_str(&aliases);
        }
        if matches!(
            interface_kind(req_iface),
            Some(CollectionKind::Mapping | CollectionKind::MutableMapping)
        ) && let Some(iterable_identity) = map_iterable_identity(&req_iface.generic_args)
        {
            let iterable_name = context.projected_name(&iterable_identity);
            body.push('\n');
            body.push_str("    def _iter_pairs(self):\n");
            body.push_str(&format!(
                "        return iter({}(self._obj))\n",
                py_runtime_symbol(context, &iterable_identity, &iterable_name)
            ));
        }
        body.push_str(&super::super::collections::protocol_helper_methods(
            req_iface,
            &iface_plan.collection_helpers,
            &symbol,
            context,
            super::super::nullability::AnnotationSurface::Runtime,
            CollectionInputContract::General,
            4,
        ));
    }
    body.push_str(&format!("\n{class_name_str}Like = {class_name_str}\n"));
    emit_module_lazy_getattr(&mut body, context, &lazy_shared_attrs, &lazy_reg_entries);

    let used = collect_identifiers(&body);

    // Collect TYPE_CHECKING imports and prune unused entries.
    let mut type_checking_imports = Vec::new();
    for identity in &collection_identities {
        let identity = context.normalize_identity(identity);
        if !delegate_names.contains(&identity) {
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
        .filter(|identity| !runtime_delegate_names.contains(*identity))
        .collect();
    output_only_delegates.sort();
    for identity in output_only_delegates {
        let module = context.implementation_module(identity);
        let callable =
            context.delegate_helper_for_identity(identity, "delegate-callable", "Callable");
        type_checking_imports.push(format!("from .{module} import {callable}  # noqa: F401\n"));
    }

    let mut sorted_imports: Vec<_> = class_type_imports.iter().collect();
    sorted_imports
        .sort_by(|a, b| (&a.namespace, &a.name, &a.kind).cmp(&(&b.namespace, &b.name, &b.kind)));
    for r in &sorted_imports {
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
    let type_checking_imports = filter_relative_import_lines(context, type_checking_imports, &used);
    let mut runtime_used = used.clone();
    if !type_checking_imports.is_empty() {
        runtime_used.insert("TYPE_CHECKING");
    }

    let mut out = String::new();
    out.push_str(HEADER);
    out.push_str(FUTURE_ANNOTATIONS);
    out.push_str(&filtered_runtime_imports(context, &runtime_used, &body));
    if input_contract == CollectionInputContract::ResourceDictionary {
        out.push_str(&format!(
            "from dynwinrt import to_winrt_object as {}\n\
             from dynwinrt.values import PropertyType as {}\n",
            context.support_symbol_reference(PythonSupportSymbol::BoxObject),
            context.support_symbol_reference(PythonSupportSymbol::PropertyType),
        ));
    }
    if has_xaml_registration {
        out.push_str(
            "from dynwinrt import register_xaml_runtime_class as _dynwinrt_register_xaml_runtime_class\n",
        );
    }
    if winui::is_dispatcher_queue(class) {
        out.push_str("import asyncio\n");
    }
    let used_mixins = collection_mixins
        .iter()
        .copied()
        .filter(|mixin| used.contains(mixin))
        .collect::<Vec<_>>();
    if !used_mixins.is_empty() {
        out.push_str(&format!(
            "from dynwinrt.dynwinrt import {}\n",
            used_mixins.join(", ")
        ));
    }
    if has_buffer_protocol || has_inline_buffer_iface {
        out.push_str("from dynwinrt.dynwinrt import _DynWinRTBufferBase\n");
    }
    if methods_have_async_output(
        class
            .all_interfaces()
            .flat_map(|interface| interface.methods.iter()),
    ) {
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
    super::emit_return_resolvers(
        &mut out,
        context,
        &used,
        class.all_interfaces().flat_map(|i| &i.methods),
    );
    out.push_str(&body);
    out
}

fn default_constructor_name(has_create_factory: bool) -> &'static str {
    if has_create_factory {
        "create_default"
    } else {
        "create"
    }
}

fn split_composable_params<'a>(
    method: &'a MethodMeta,
    in_params: &[&'a ParamMeta],
) -> Option<(usize, Vec<&'a ParamMeta>)> {
    let outer = *in_params.last()?;
    let outer_name = outer.name.to_ascii_lowercase();
    let is_outer_name = outer_name == "outer"
        || outer_name == "base"
        || outer_name == "baseinterface"
        || outer_name == "outerinterface";
    let has_inner_output = method.params.iter().any(|param| {
        param.direction == ParamDirection::Out
            && matches!(param.typ, TypeMeta::Object)
            && param.name.to_ascii_lowercase().contains("inner")
    });
    if !is_outer_name || !matches!(outer.typ, TypeMeta::Object) || !has_inner_output {
        return None;
    }
    Some((
        in_params.len() - 1,
        in_params[..in_params.len() - 1].to_vec(),
    ))
}

fn method_constructs_class(method: &MethodMeta, class: &ClassMeta) -> bool {
    matches!(
        method.return_type.as_ref(),
        Some(TypeMeta::RuntimeClass { namespace, name, .. })
            if namespace == &class.namespace && name == &class.name
    )
}

/// A constructor candidate for `__init__` dispatch: public params + call expression.
struct PyCtorCandidate<'a> {
    /// Only the public (outer-stripped) input params, in call order.
    public_params: Vec<&'a ParamMeta>,
    /// Full call expression, e.g. `type(self).create_instance(_bound[0], None)`.
    call_expr: String,
    /// Tie-breaker between constructors whose parameters sort equally: the call
    /// under pre-CLR-name method names, so renaming never reorders dispatch.
    order_key: String,
    /// Aggregated `(factory_expr, call_expr)` for Python subclasses (`call_expr`
    /// receives `_factory`, which is deterministically released in `finally:`).
    /// `None` means subclass activation is not semantically available.
    composed_call_expr: Option<(String, String)>,
    /// True when declared solely via `ConstructorKind::ProtectedComposition`:
    /// callable from Python subclasses (`super().__init__(...)`), rejected on direct `Cls(...)`.
    is_protected: bool,
}

fn build_ctor_candidates<'a>(
    context: &PythonProjectionContext,
    class: &'a ClassMeta,
    statics: &ScopePlan<'_>,
) -> Vec<PyCtorCandidate<'a>> {
    fn push_unique<'a>(candidates: &mut Vec<PyCtorCandidate<'a>>, candidate: PyCtorCandidate<'a>) {
        if let Some(existing) = candidates.iter_mut().find(|existing| {
            existing.public_params.len() == candidate.public_params.len()
                && existing
                    .public_params
                    .iter()
                    .zip(&candidate.public_params)
                    .all(|(left, right)| left.name == right.name && left.typ == right.typ)
        }) {
            if existing.composed_call_expr.is_none() {
                existing.composed_call_expr = candidate.composed_call_expr;
            }
            if existing.is_protected && !candidate.is_protected {
                existing.is_protected = false;
                existing.call_expr = candidate.call_expr;
            }
            return;
        }
        candidates.push(candidate);
    }

    let mut candidates: Vec<PyCtorCandidate<'a>> = Vec::new();
    let has_create_factory = class.factory_interfaces.iter().any(|iface| {
        iface.methods.iter().any(|m| {
            let snake = to_snake_case(&m.name);
            snake == "create" || snake.starts_with("create")
        })
    });

    for constructor in &class.constructors {
        match constructor.kind {
            ConstructorKind::DefaultActivation => {
                let ctor_name = default_constructor_name(has_create_factory);
                let call_expr = format!("type(self).{}()", ctor_name);
                push_unique(
                    &mut candidates,
                    PyCtorCandidate {
                        public_params: Vec::new(),
                        order_key: call_expr.clone(),
                        call_expr,
                        composed_call_expr: None,
                        is_protected: false,
                    },
                );
            }
            ConstructorKind::FactoryActivation => {
                let Some(factory_ref) = constructor.factory_interface.as_ref() else {
                    continue;
                };
                let Some(factory) = class.factory_interfaces.iter().find(|iface| {
                    iface.namespace == factory_ref.namespace && iface.name == factory_ref.name
                }) else {
                    continue;
                };
                for method in &factory.methods {
                    if !method_constructs_class(method, class) {
                        continue;
                    }
                    let in_params = crate::codegen::winrt::shared::imports::get_in_params(method);
                    let (call_name, previous_name) = static_attributes(statics, method);
                    let call_expr = build_factory_call_expr(call_name, &in_params, None);
                    let order_key = build_factory_call_expr(previous_name, &in_params, None);
                    push_unique(
                        &mut candidates,
                        PyCtorCandidate {
                            public_params: in_params,
                            call_expr,
                            order_key,
                            composed_call_expr: None,
                            is_protected: false,
                        },
                    );
                }
            }
            ConstructorKind::PublicComposition | ConstructorKind::ProtectedComposition => {
                let is_protected = constructor.kind == ConstructorKind::ProtectedComposition;
                let Some(factory_ref) = constructor.factory_interface.as_ref() else {
                    continue;
                };
                let Some(factory) = class.factory_interfaces.iter().find(|iface| {
                    iface.namespace == factory_ref.namespace && iface.name == factory_ref.name
                }) else {
                    continue;
                };
                for method in &factory.methods {
                    if !method_constructs_class(method, class) {
                        continue;
                    }
                    let in_params = crate::codegen::winrt::shared::imports::get_in_params(method);
                    let Some((outer_index, public_params)) =
                        split_composable_params(method, &in_params)
                    else {
                        continue;
                    };
                    let (call_name, previous_name) = static_attributes(statics, method);
                    let call_expr =
                        build_factory_call_expr(call_name, &in_params, Some(outer_index));
                    let order_key =
                        build_factory_call_expr(previous_name, &in_params, Some(outer_index));
                    let inner_output_index = method
                        .params
                        .iter()
                        .filter(|param| param.direction != ParamDirection::In)
                        .position(|param| param.name.to_ascii_lowercase().contains("inner"))
                        .expect("split_composable_params verified the inner output");
                    let instance_output_index = method
                        .params
                        .iter()
                        .filter(|param| param.direction != ParamDirection::In)
                        .count();
                    let wrapped_args = public_params
                        .iter()
                        .enumerate()
                        .map(|(index, param)| {
                            crate::codegen::winrt::python::method::py_wrap_composed_arg(
                                &format!("_bound[{index}]"),
                                &param.typ,
                                context,
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    let composed_factory_expr = format!(
                        "{class}._get_f_{factory}()",
                        class = context.class_name(class),
                        factory = interface_symbol(context, factory),
                    );
                    let composed_call_expr = format!(
                        "{slot_call}.invoke_composed_with_plan(_factory, [{wrapped_args}], {outer_index}, {inner_output_index}, {instance_output_index}, {agile}, _override_interfaces)",
                        slot_call = SlotAccessor::for_local(
                            factory,
                            &context.registration_symbol(factory),
                        )
                        .call(method.vtable_index),
                        agile = if class.is_agile { "True" } else { "False" },
                    );
                    push_unique(
                        &mut candidates,
                        PyCtorCandidate {
                            public_params,
                            call_expr,
                            order_key,
                            composed_call_expr: Some((composed_factory_expr, composed_call_expr)),
                            is_protected,
                        },
                    );
                }
            }
        }
    }

    candidates
}

/// The attributes implementing a constructor factory method now and before
/// CLR-name grouping.
fn static_attributes<'p>(statics: &'p ScopePlan<'_>, method: &MethodMeta) -> (&'p str, &'p str) {
    let planned = "constructor factory methods are planned static methods";
    (
        statics.attribute(method).expect(planned),
        statics.previous_attribute(method).expect(planned),
    )
}

/// Build a `type(self).<method>(_bound[0], _bound[1], ..., None_for_outer)` call.
fn build_factory_call_expr(
    call_name: &str,
    in_params: &[&ParamMeta],
    outer_index: Option<usize>,
) -> String {
    let mut public_idx = 0usize;
    let args = in_params
        .iter()
        .enumerate()
        .map(|(index, _)| {
            if outer_index == Some(index) {
                "DynWinRTValue.null_value()".to_string()
            } else {
                let arg = format!("_bound[{public_idx}]");
                public_idx += 1;
                arg
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("type(self).{call_name}({args})")
}

fn python_tuple(values: &[String]) -> String {
    if values.is_empty() {
        "()".to_string()
    } else {
        format!(
            "({},)",
            values
                .iter()
                .map(|value| format!("'{value}'"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn generate_python_constructor(
    context: &PythonProjectionContext,
    class: &ClassMeta,
    statics: &ScopePlan<'_>,
    supported_override_names: &[String],
    has_override_specs: bool,
) -> String {
    let mut out = String::new();
    let native_projectable = super::super::has_native_projector(class);
    let json_contract = stock_json_class_contract(class);
    let mut candidates = build_ctor_candidates(context, class, statics);
    candidates.sort_by(|left, right| {
        crate::codegen::winrt::python::member_plan::cmp_python_dispatch_params(
            &left.public_params,
            &right.public_params,
        )
        .then_with(|| left.order_key.cmp(&right.order_key))
    });
    let has_composable_ctor = candidates
        .iter()
        .any(|candidate| candidate.composed_call_expr.is_some());
    let has_public_ctor = candidates.iter().any(|candidate| !candidate.is_protected);
    let has_xaml_registration = has_composable_ctor
        && class
            .default_interface
            .as_ref()
            .is_some_and(|interface| !interface.iid.is_empty());
    let native_override_names = if has_composable_ctor {
        let mut names = class
            .overridable_interfaces
            .iter()
            .flat_map(|interface| interface.methods.iter())
            .map(super::super::implementation::overridable_method_name)
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        Some(python_tuple(&names))
    } else {
        None
    };
    let supported_override_names_expr = python_tuple(supported_override_names);

    if !native_projectable {
        if candidates.is_empty() {
            out.push_str("    def __init__(self, *args, **kwargs):\n");
            out.push_str(&format!(
                "        raise TypeError(\"{} cannot be constructed directly\")\n\n",
                context.class_name(class)
            ));
            return out;
        }
    } else if candidates.is_empty()
        && !has_composable_ctor
        && !class.has_public_composition()
        && json_contract.is_none()
    {
        // __new__, _set_native, __init__, _from_native, and as_interface are
        // inherited directly from _ProjectedBase.
        return out;
    }

    if !candidates.is_empty() {
        out.push_str("    def __new__(cls, *args, **kwargs):\n");
        if native_projectable {
            out.push_str(
                "        if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):\n\
                 \x20           return super().__new__(cls, args[0])\n",
            );
        }
        out.push_str(&format!(
            "        if cls is {}:\n",
            context.class_name(class)
        ));
        if !has_public_ctor {
            out.push_str(&format!(
                "            raise TypeError(\"{} cannot be constructed directly; subclass it to use its protected constructor\")\n",
                context.class_name(class)
            ));
        } else {
            let dispatch = candidates
                .iter()
                .filter(|candidate| !candidate.is_protected)
                .map(|candidate| DispatchCandidate {
                    legacy_preservation: None,
                    params: candidate.public_params.clone(),
                    guards: None,
                    body: vec![format!(
                        "return {}",
                        candidate.call_expr.replace("type(self)", "cls")
                    )],
                })
                .collect::<Vec<_>>();
            emit_dispatch(&mut out, "            ", &dispatch, None, context);
        }
        out.push_str("        return super().__new__(cls)\n\n");
    }

    if has_composable_ctor || json_contract.is_some() {
        if has_composable_ctor {
            out.push_str(
                "    def _set_native(self, obj: DynWinRTValue, _allow_native_overrides=False, _composition_owner=None):\n",
            );
        } else {
            out.push_str("    def _set_native(self, obj: DynWinRTValue):\n");
        }
        if let Some(native_override_names) = &native_override_names {
            out.push_str(&format!(
                "        if type(self) is not {}:\n",
                context.class_name(class)
            ));
            out.push_str("            _native_members = set()\n");
            out.push_str(&format!(
                "            for _type in type(self).__mro__:\n\
                 \x20               if _type is {}:\n\
                 \x20                   break\n\
                 \x20               _native_members.update(_type.__dict__)\n",
                context.class_name(class)
            ));
            out.push_str(&format!(
                "            _native_overrides = sorted(_native_members.intersection({native_override_names}))\n"
            ));
            out.push_str("            if _native_overrides:\n");
            out.push_str(&format!(
                "                if _allow_native_overrides:\n                    pass\n                else:\n                    raise TypeError(\"{} native overrides require composable construction: \" + \", \".join(_native_overrides))\n",
                context.class_name(class)
            ));
        }
        if let Some(contract) = json_contract {
            out.push_str(&format!(
                "        if not obj._matches_runtime_class(WinGUID.parse('{}'), '{}'):\n\
                 \x20           raise TypeError('Expected a native {}')\n",
                contract.class_iid, contract.class_name, contract.class_name
            ));
        }
        out.push_str("        super()._set_native(obj)\n");
        if has_composable_ctor {
            out.push_str(
                "        if _composition_owner is not None:\n\
                 \x20           self._dynwinrt_composition_owner = _composition_owner\n\
                 \x20           if self._obj is not obj:\n\
                 \x20               self._obj._transfer_composition_gc(obj)\n\
                 \x20           if getattr(self, '_collection_obj', None) is not None:\n\
                 \x20               self._collection_obj._attach_composition_gc(_composition_owner)\n",
            );
        }
        out.push('\n');
    }

    if has_xaml_registration && let Some(native_override_names) = &native_override_names {
        out.push_str("    @classmethod\n");
        out.push_str(
            "    def register_xaml_runtime_class(cls, runtime_class_name: str, control_type: type):\n",
        );
        out.push_str(&format!(
            "        \"\"\"Register a Python `{}` subclass for process-local XAML markup activation.\"\"\"\n",
            context.class_name(class)
        ));
        out.push_str(&format!(
            "        if not isinstance(control_type, type) or control_type is {} or not issubclass(control_type, {}):\n",
            context.class_name(class), context.class_name(class)
        ));
        out.push_str(&format!(
            "            raise TypeError(\"control_type must be a Python subclass of {}\")\n",
            context.class_name(class)
        ));
        out.push_str("        _native_members = set()\n");
        out.push_str(&format!(
            "        for _type in control_type.__mro__:\n\
             \x20           if _type is {}:\n\
             \x20               break\n\
             \x20           _native_members.update(_type.__dict__)\n",
            context.class_name(class)
        ));
        out.push_str(&format!(
            "        _native_overrides = sorted(_native_members.intersection({native_override_names}))\n"
        ));
        out.push_str(&format!(
            "        _unsupported_native_overrides = sorted(set(_native_overrides).difference({supported_override_names_expr}))\n"
        ));
        out.push_str("        if _unsupported_native_overrides:\n");
        out.push_str(&format!(
            "            raise TypeError(\"{} native override ABI is unsupported: \" + \", \".join(_unsupported_native_overrides))\n",
            context.class_name(class)
        ));
        let default_iid = class
            .default_interface
            .as_ref()
            .map(|interface| format!("IID_{}", interface_symbol(context, interface)))
            .expect("composable runtime class has a default interface");
        out.push_str(&format!(
            "        return _dynwinrt_register_xaml_runtime_class(runtime_class_name, '{}', {default_iid}, control_type, _native_overrides)\n\n",
            class.full_name
        ));
    }

    if candidates.is_empty() && !has_composable_ctor && !class.has_public_composition() {
        return out;
    }

    out.push_str("    def __init__(self, *args, **kwargs):\n");
    out.push_str(
        "        if getattr(self, '_dynwinrt_native_ready', False):\n\
         \x20           return\n",
    );
    if native_projectable {
        out.push_str(
            "        if len(args) == 1 and not kwargs and isinstance(args[0], DynWinRTValue):\n\
             \x20           self._set_native(args[0])\n\
             \x20           return\n",
        );
    }

    if has_composable_ctor {
        let native_override_names = native_override_names
            .as_ref()
            .expect("composable override names");
        out.push_str(&format!(
            "        _is_python_subclass = type(self) is not {}\n",
            context.class_name(class)
        ));
        if !has_public_ctor {
            out.push_str(&format!(
                "        if not _is_python_subclass:\n\
                 \x20           raise TypeError(\"{} cannot be constructed directly; subclass it to use its protected constructor\")\n",
                context.class_name(class)
            ));
        }
        out.push_str("        if _is_python_subclass:\n");
        out.push_str("            _native_members = set()\n");
        out.push_str(&format!(
            "            for _type in type(self).__mro__:\n\
             \x20               if _type is {}:\n\
             \x20                   break\n\
             \x20               _native_members.update(_type.__dict__)\n",
            context.class_name(class)
        ));
        out.push_str(&format!(
            "            _native_overrides = sorted(_native_members.intersection({native_override_names}))\n"
        ));
        out.push_str(&format!(
            "            _unsupported_native_overrides = sorted(set(_native_overrides).difference({supported_override_names_expr}))\n"
        ));
        out.push_str("            if _unsupported_native_overrides:\n");
        out.push_str(&format!(
            "                raise TypeError(\"{} native override ABI is unsupported: \" + \", \".join(_unsupported_native_overrides))\n",
            context.class_name(class)
        ));
        out.push_str("            _override_interfaces = []\n");
        if has_override_specs {
            out.push_str(
                "            if _native_overrides:\n\
                 \x20               _native_override_set = set(_native_overrides)\n\
                 \x20               for _spec, _plan_box in _dynwinrt_override_specs:\n\
                 \x20                   _ovr = _override_make_interface(_spec, _plan_box, self, _native_override_set)\n\
                 \x20                   if _ovr is not None:\n\
                 \x20                       _override_interfaces.append(_ovr)\n",
            );
        }
    }
    let push_composed_init_branch = |body: &mut Vec<String>,
                                     composed: &(String, String),
                                     needs_temps: bool| {
        let (factory_expr, composed_call) = composed;
        body.push("if _is_python_subclass:".to_string());
        if needs_temps {
            body.push("    _temps: list[DynWinRTValue] = []".to_string());
            body.push("    try:".to_string());
            body.push(format!("        _factory = {factory_expr}"));
            body.push("        try:".to_string());
            body.push(format!(
                "            _composed_obj, _composed_owner = {composed_call}"
            ));
            body.push("        finally:".to_string());
            body.push("            _factory.release()".to_string());
            body.push("    finally:".to_string());
            body.push(format!(
                "        {}(_temps)",
                context.support_symbol_reference(PythonSupportSymbol::ReleaseTemps)
            ));
        } else {
            body.push(format!("    _factory = {factory_expr}"));
            body.push("    try:".to_string());
            body.push(format!(
                "        _composed_obj, _composed_owner = {composed_call}"
            ));
            body.push("    finally:".to_string());
            body.push("        _factory.release()".to_string());
        }
        body.push("    _composed_ok = False".to_string());
        body.push("    try:".to_string());
        body.push(
            "        self._set_native(_composed_obj, _allow_native_overrides=True, _composition_owner=_composed_owner)"
                .to_string(),
        );
        body.push("        _composed_ok = True".to_string());
        body.push("    except BaseException:".to_string());
        body.push("        if _composed_owner is not None:".to_string());
        body.push("            _composed_owner.disconnect()".to_string());
        body.push("        _partial_obj = getattr(self, '_obj', None)".to_string());
        body.push(
            "        if _partial_obj is not None and _partial_obj is not _composed_obj:"
                .to_string(),
        );
        body.push("            _partial_obj.release()".to_string());
        body.push("        _partial_col = getattr(self, '_collection_obj', None)".to_string());
        body.push(
            "        if _partial_col is not None and _partial_col is not _composed_obj and _partial_col is not _partial_obj:"
                .to_string(),
        );
        body.push("            _partial_col.release()".to_string());
        body.push("        self._dynwinrt_native_ready = False".to_string());
        body.push("        raise".to_string());
        body.push("    finally:".to_string());
        body.push(
            "        if not _composed_ok or getattr(self, '_obj', None) is not _composed_obj:"
                .to_string(),
        );
        body.push("            _composed_obj.release()".to_string());
        body.push("    return".to_string());
    };
    let dispatch = candidates
        .iter()
        .map(|candidate| {
            let needs_temps = candidate
                .public_params
                .iter()
                .any(|param| crate::codegen::winrt::python::signature::type_needs_object_temps(&param.typ));
            let mut body = Vec::new();
            if candidate.is_protected {
                let composed_call = candidate
                    .composed_call_expr
                    .as_ref()
                    .expect("protected composition candidate has a composed call");
                push_composed_init_branch(&mut body, composed_call, needs_temps);
                body.push(format!(
                    "raise TypeError(\"{} cannot be constructed directly with a protected constructor; subclass it instead\")",
                    context.class_name(class)
                ));
            } else {
                if let Some(composed_call) = &candidate.composed_call_expr {
                    push_composed_init_branch(&mut body, composed_call, needs_temps);
                } else if has_composable_ctor {
                    body.push("if _is_python_subclass:".to_string());
                    body.push(format!(
                        "    raise TypeError(\"{} does not support Python subclass construction for this constructor\")",
                        context.class_name(class)
                    ));
                }
                body.push(format!("self._set_native({}._obj)", candidate.call_expr));
                body.push("return".to_string());
            }
            DispatchCandidate {
                legacy_preservation: None,
                params: candidate.public_params.clone(),
                guards: None,
                body,
            }
        })
        .collect::<Vec<_>>();
    emit_dispatch(&mut out, "        ", &dispatch, None, context);
    if candidates.is_empty() {
        out.push_str(&format!(
            "        raise TypeError(\"{} cannot be constructed directly\")\n\n",
            context.class_name(class)
        ));
    } else {
        let mut seen = HashSet::new();
        let signatures = candidates
            .iter()
            .map(|candidate| {
                format!(
                    "{}({})",
                    context.class_name(class),
                    super::super::type_helpers::py_constructor_param_list(
                        &candidate.public_params,
                        context,
                    )
                )
            })
            .filter(|signature| seen.insert(signature.clone()))
            .collect::<Vec<_>>()
            .join("; ");
        let expected = serde_json::to_string(&signatures).expect("constructor signature string");
        out.push_str(&format!(
            "        raise {}('{}', {expected}, args, kwargs)\n\n",
            context.support_symbol_reference(PythonSupportSymbol::CtorError),
            context.class_name(class),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::ConstructorMeta;
    use crate::types::{TypeKind, TypeRef};
    use std::process::Command;

    fn enum_type(name: &str) -> TypeMeta {
        TypeMeta::Enum {
            namespace: "Contoso".into(),
            name: name.into(),
            underlying: Box::new(TypeMeta::I32),
            members: Vec::new(),
            is_flags: false,
            doc: None,
            deprecated: None,
        }
    }

    fn constructor_method(name: &str, vtable_index: usize, typ: TypeMeta) -> MethodMeta {
        MethodMeta {
            name: name.into(),
            raw_name: name.into(),
            vtable_index,
            params: vec![ParamMeta {
                name: "value".into(),
                typ,
                direction: ParamDirection::In,
            }],
            return_type: Some(TypeMeta::RuntimeClass {
                namespace: "Contoso".into(),
                name: "Widget".into(),
                default_interface: None,
            }),
            ..Default::default()
        }
    }

    fn constructor_class(factory_methods: Vec<MethodMeta>) -> ClassMeta {
        ClassMeta {
            name: "Widget".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.Widget".into(),
            factory_interfaces: vec![InterfaceMeta {
                name: "IWidgetFactory".into(),
                namespace: "Contoso".into(),
                methods: factory_methods,
                ..Default::default()
            }],
            constructors: vec![ConstructorMeta {
                kind: ConstructorKind::FactoryActivation,
                factory_interface: Some(TypeRef {
                    namespace: "Contoso".into(),
                    name: "IWidgetFactory".into(),
                    kind: TypeKind::Interface,
                }),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn constructor_reuses_duplicate_slot_private_overload_names() {
        let integer = constructor_method("Create", 6, TypeMeta::I32);
        let text = constructor_method("Create", 6, TypeMeta::String);
        let factory = |name: &str, method| InterfaceMeta {
            name: name.into(),
            namespace: "Contoso".into(),
            methods: vec![method],
            ..Default::default()
        };
        let class = ClassMeta {
            name: "Widget".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.Widget".into(),
            factory_interfaces: vec![
                factory("IWidgetFactory", integer),
                factory("IWidgetFactory2", text),
            ],
            constructors: vec![
                ConstructorMeta {
                    kind: ConstructorKind::FactoryActivation,
                    factory_interface: Some(TypeRef {
                        namespace: "Contoso".into(),
                        name: "IWidgetFactory".into(),
                        kind: TypeKind::Interface,
                    }),
                },
                ConstructorMeta {
                    kind: ConstructorKind::FactoryActivation,
                    factory_interface: Some(TypeRef {
                        namespace: "Contoso".into(),
                        name: "IWidgetFactory2".into(),
                        kind: TypeKind::Interface,
                    }),
                },
            ],
            ..Default::default()
        };

        let code = generate_class(&PythonProjectionContext::default(), &class, &HashSet::new());
        assert!(code.contains("def _create_6_0("), "{code}");
        assert!(code.contains("def _create_6_1("), "{code}");
        assert!(code.contains("type(self)._create_6_0(_bound[0])"), "{code}");
        assert!(code.contains("type(self)._create_6_1(_bound[0])"), "{code}");
        assert!(!code.contains("type(self)._create_6(_bound[0])"), "{code}");
    }

    fn map_interface(name: &str, value: TypeMeta) -> InterfaceMeta {
        InterfaceMeta {
            name: name.into(),
            namespace: "Windows.Foundation.Collections".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            generic_piid: Some(crate::codegen::winrt::python::collections::IMAP_PIID.into()),
            generic_name: Some("IMap`2".into()),
            generic_args: vec![TypeMeta::String, value],
            ..Default::default()
        }
    }

    #[test]
    fn map_runtime_class_declares_the_codegen_dispatch_interface() {
        let object_map = map_interface("IMap_String_Object", TypeMeta::Object);
        let default_map = ClassMeta {
            name: "DefaultMap".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.DefaultMap".into(),
            default_interface: Some(object_map.clone()),
            is_referenced_as_value: true,
            ..Default::default()
        };
        let code = generate_class(
            &PythonProjectionContext::default(),
            &default_map,
            &HashSet::new(),
        );
        assert!(
            code.contains("_dynwinrt_map_dispatch = (IID_IMap_String_Object, '_obj')"),
            "{code}"
        );
        assert!(
            !code.contains("self._collection_obj ="),
            "default collection interface must dispatch through _obj:\n{code}"
        );

        let required_map = ClassMeta {
            name: "RequiredMap".into(),
            namespace: "Contoso".into(),
            full_name: "Contoso.RequiredMap".into(),
            default_interface: Some(InterfaceMeta {
                name: "IRequiredMap".into(),
                namespace: "Contoso".into(),
                iid: "22222222-2222-2222-2222-222222222222".into(),
                ..Default::default()
            }),
            required_interfaces: vec![object_map],
            is_referenced_as_value: true,
            ..Default::default()
        };
        let code = generate_class(
            &PythonProjectionContext::default(),
            &required_map,
            &HashSet::new(),
        );
        assert!(
            code.contains("_dynwinrt_map_dispatch = (IID_IMap_String_Object, '_collection_obj')"),
            "{code}"
        );
        assert!(
            code.contains("_dynwinrt_collection_iid = IID_IMap_String_Object"),
            "{code}"
        );
    }

    fn run_python(script: &str) -> String {
        fn invoke(
            program: &str,
            args: &[&str],
            script: &str,
        ) -> std::io::Result<std::process::Output> {
            let mut command = Command::new(program);
            for arg in args {
                command.arg(arg);
            }
            command.arg(script).output()
        }

        let output = invoke("python", &["-c"], script).or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                invoke("py", &["-3", "-c"], script)
            } else {
                Err(error)
            }
        });
        let output = output.unwrap_or_else(|error| panic!("failed to launch Python: {error}"));
        assert!(
            output.status.success(),
            "python script failed\nstdout:\n{}\nstderr:\n{}\nscript:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            script
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn python_constructor_enum_overload_prefers_enum_over_i32_in_both_orders() {
        let integer = constructor_method("Create", 6, TypeMeta::I32);
        let enumeration = constructor_method("Create2", 7, enum_type("Mode"));
        let context =
            PythonProjectionContext::packaged([enum_type("Mode").type_identity()]).unwrap();

        let forward_class = constructor_class(vec![integer.clone(), enumeration.clone()]);
        let reverse_class = constructor_class(vec![enumeration, integer]);
        let forward = generate_python_constructor(
            &context,
            &forward_class,
            &ClassMemberPlan::new(&forward_class, &context).statics,
            &[],
            false,
        );
        let reverse = generate_python_constructor(
            &context,
            &reverse_class,
            &ClassMemberPlan::new(&reverse_class, &context).statics,
            &[],
            false,
        );

        assert_eq!(forward, reverse);
        assert!(forward.contains(
            "isinstance(_bound[0], int) and not isinstance(_bound[0], bool) and not isinstance(_bound[0], __import__('enum').Enum)"
        ));
        assert!(
            forward.contains("isinstance(_bound[0], _dynwinrt_symbol('contoso.mode', 'Mode'))")
        );
        let forward_script = forward.replace("if cls is Widget:", "if cls is WidgetForward:");
        let reverse_script = reverse.replace("if cls is Widget:", "if cls is WidgetReverse:");

        let script = format!(
            r#"from enum import IntEnum
import json

class DynWinRTValue:
    pass

def _dynwinrt_bind_overload(parameter_names, args, kwargs):
    if kwargs:
        if args:
            return None
        if len(kwargs) != len(parameter_names) or any(name not in kwargs for name in parameter_names):
            return None
        return tuple(kwargs[name] for name in parameter_names)
    return args if len(args) == len(parameter_names) else None

def _dynwinrt_projected_from_native(cls, obj, setter_name):
    return obj

def _dynwinrt_track_projected(obj, name):
    return None

def _dynwinrt_cache_projected(*args, **kwargs):
    return None

def _dynwinrt_from_value(cls, obj):
    return cls(obj)

def _dynwinrt_ctor_error(name, expected, args, kwargs):
    return TypeError(f"No matching constructor for {{name}}")

def _dynwinrt_symbol(module, name):
    return globals()[name]

class Mode(IntEnum):
    VALUE = 1

class OtherMode(IntEnum):
    VALUE = 1

class _CtorResult:
    def __init__(self, value):
        self._obj = value

class WidgetForward:
    @staticmethod
    def _create_6(value):
        return _CtorResult("i32")

    @staticmethod
    def _create_7(value):
        return _CtorResult("enum")

{forward_script}

class WidgetReverse:
    @staticmethod
    def _create_6(value):
        return _CtorResult("i32")

    @staticmethod
    def _create_7(value):
        return _CtorResult("enum")

{reverse_script}

def exercise(widget_type):
    enum_widget = widget_type(Mode.VALUE)
    int_widget = widget_type(42)
    results = [enum_widget._obj, int_widget._obj]
    try:
        widget_type(OtherMode.VALUE)
    except TypeError as error:
        results.append(type(error).__name__)
    else:
        results.append("unexpected")
    return results

print(json.dumps([exercise(WidgetForward), exercise(WidgetReverse)]))
"#
        );

        assert_eq!(
            run_python(&script),
            r#"[["enum", "i32", "TypeError"], ["enum", "i32", "TypeError"]]"#
        );
    }

    #[test]
    fn delegate_constructor_accepts_native_delegate_object() {
        let delegate = TypeMeta::Delegate {
            namespace: "Contoso".into(),
            name: "WorkItemHandler".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        };
        let context = PythonProjectionContext::standalone([delegate.type_identity()]).unwrap();
        let class = constructor_class(vec![constructor_method("Create", 6, delegate)]);
        let code = generate_python_constructor(
            &context,
            &class,
            &ClassMemberPlan::new(&class, &context).statics,
            &[],
            false,
        );
        assert!(
            code.contains("isinstance(_bound[0], DynWinRtDelegate)"),
            "{code}"
        );
        let script = format!(
            r#"
class DynWinRTValue:
    pass

class DynWinRtDelegate:
    pass

def _dynwinrt_ctor_error(name, expected, args, kwargs):
    return TypeError(f"No matching constructor for {{name}}")

def _dynwinrt_bind_overload(parameter_names, args, kwargs):
    if kwargs or len(args) != len(parameter_names):
        return None
    return args

class _CtorResult:
    def __init__(self, value):
        self._obj = value

class Widget:
    @staticmethod
    def create(value):
        return _CtorResult("delegate")

{code}

print(Widget(DynWinRtDelegate())._obj)
"#
        );
        assert_eq!(run_python(&script), "delegate");
    }
}
