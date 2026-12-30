// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

pub(crate) mod collections;
pub(crate) mod delegates;
mod docs;
mod generator;
mod implementation;
pub(crate) mod member_plan;
pub(crate) mod method;
pub(crate) mod naming;
mod native_types;
pub(crate) mod nullability;
mod shared;
pub(crate) mod signature;
pub(crate) mod structs;
pub(crate) mod stub_helpers;
pub mod stubs;
pub(crate) mod type_helpers;

pub use super::shared::implementation_symbols::ImplementationHelper;
pub use generator::*;

/// Generate a runtime class `.py` module and optional `.pyi` stub while sharing
/// struct discovery, module naming context, and `ClassMemberPlan` computation.
pub fn generate_class_pair(
    context: &PythonProjectionContext,
    class: &crate::meta::ClassMeta,
    shared_iids: &std::collections::HashSet<String>,
    pyi: bool,
) -> (String, Option<String>) {
    let (code, stub, _) = generate_class_pair_with_mixins(context, class, shared_iids, pyi);
    (code, stub)
}

/// Also report whether this class needs stubs for dynamically installed members.
pub fn generate_class_pair_with_mixins(
    context: &PythonProjectionContext,
    class: &crate::meta::ClassMeta,
    shared_iids: &std::collections::HashSet<String>,
    pyi: bool,
) -> (String, Option<String>, bool) {
    let used_structs =
        crate::codegen::winrt::shared::structs::collect_used_structs_from_class_and_callbacks(
            class,
        );
    let module_context = context.for_class_module(class, &used_structs);
    let module_context = module_context.as_ref();
    let plan = member_plan::ClassMemberPlan::new(class, module_context);
    // Without stubs, type checkers need the members in the class body even if
    // the package still contains providers for previously generated classes.
    let mixins = if pyi {
        plan.mixins(class, module_context, shared_iids)
    } else {
        member_plan::ClassMixins::default()
    };
    let code = generator::generate_class_with_plan(
        module_context,
        class,
        shared_iids,
        &used_structs,
        &plan,
        &mixins,
    );
    let stub = pyi.then(|| {
        stubs::generate_class_stub_with_plan(
            module_context,
            class,
            shared_iids,
            &used_structs,
            &plan,
        )
    });
    (code, stub, !mixins.sources.is_empty())
}

pub fn has_cast_members(interface: &crate::meta::InterfaceMeta) -> bool {
    !member_plan::cast_members(interface).is_empty()
}

pub fn implementation_helper_records(
    context: &PythonProjectionContext,
    interface: &crate::meta::InterfaceMeta,
) -> Vec<ImplementationHelper> {
    let mut projected = interface.clone();
    projected.name = context.projected_name_for_interface(interface);
    let projection = if interface.is_delegate() {
        implementation::project_delegate(context, &projected)
    } else {
        implementation::project(context, &projected)
    };
    if !projection.supported && !interface.is_delegate() {
        return Vec::new();
    }
    super::shared::implementation_symbols::interface_helpers(&projected, true)
        .into_iter()
        .map(|mut helper| {
            helper.name =
                context.implementation_helper_name(&projected, &helper.key, &helper.suffix);
            helper.implementation_name = helper.name.clone();
            helper
        })
        .filter(|helper| projection.exports.contains(&helper.name))
        .collect()
}
pub use naming::{
    PythonProjectionContext, PythonTypeIdentity, python_identity_display_name,
    python_namespace_segments, python_public_module_name, python_public_qualified_module_name,
    to_snake_case_filename,
};

pub(crate) fn has_projectable_default_interface(class: &crate::meta::ClassMeta) -> bool {
    let Some(default_interface) = class.default_interface.as_ref() else {
        return false;
    };
    if default_interface.iid.is_empty() && default_interface.generic_piid.is_none() {
        return false;
    }
    !default_interface.methods.is_empty()
        || !class.required_interfaces.is_empty()
        || !class.overridable_interfaces.is_empty()
        || class.base_class.is_some()
        || !class.constructors.is_empty()
        || class.is_referenced_as_value
        || class
            .factory_interfaces
            .iter()
            .chain(class.static_interfaces.iter())
            .any(|interface| {
                interface.methods.iter().any(|method| {
                    matches!(
                        method.return_type.as_ref(),
                        Some(crate::types::TypeMeta::RuntimeClass {
                            namespace,
                            name,
                            ..
                        }) if namespace == &class.namespace && name == &class.name
                    )
                })
            })
}

pub fn has_native_projector(class: &crate::meta::ClassMeta) -> bool {
    has_projectable_default_interface(class)
        || class
            .default_interface
            .as_ref()
            .is_some_and(|interface| !interface.iid.is_empty())
}

pub(crate) fn collect_referenced_delegate_names(
    methods: &[crate::meta::MethodMeta],
    context: &PythonProjectionContext,
) -> std::collections::HashSet<PythonTypeIdentity> {
    fn collect(
        typ: &crate::types::TypeMeta,
        context: &PythonProjectionContext,
        result: &mut std::collections::HashSet<PythonTypeIdentity>,
    ) {
        use crate::types::TypeMeta;
        if context.is_delegate_type(typ)
            && result.insert(context.identity_for_type(typ))
            && let Some(invoke) = context.delegate_invoke(typ)
        {
            // Invoke arguments may themselves be delegates, whose stub modules
            // export ABI constants rather than a Python class to import.
            for parameter in &invoke.params {
                collect(&parameter.typ, context, result);
            }
            if let Some(return_type) = &invoke.return_type {
                collect(return_type, context, result);
            }
        }
        match typ {
            TypeMeta::AsyncActionWithProgress(inner)
            | TypeMeta::AsyncOperation(inner)
            | TypeMeta::Array(inner) => {
                collect(inner, context, result);
            }
            TypeMeta::AsyncOperationWithProgress(result_type, progress) => {
                collect(result_type, context, result);
                collect(progress, context, result);
            }
            TypeMeta::Parameterized { args, .. } => {
                for argument in args {
                    collect(argument, context, result);
                }
            }
            TypeMeta::RuntimeClass {
                default_interface: Some(interface),
                ..
            } => {
                collect(interface, context, result);
            }
            TypeMeta::Struct { fields, .. } => {
                for field in fields {
                    collect(&field.typ, context, result);
                }
            }
            _ => {}
        }
    }

    let mut result = std::collections::HashSet::new();
    for method in methods {
        for parameter in &method.params {
            collect(&parameter.typ, context, &mut result);
        }
        if let Some(return_type) = &method.return_type {
            collect(return_type, context, &mut result);
        }
    }
    result
}

pub(crate) fn collect_runtime_delegate_names(
    methods: &[crate::meta::MethodMeta],
    context: &PythonProjectionContext,
) -> std::collections::HashSet<PythonTypeIdentity> {
    use crate::meta::ParamDirection;

    let mut result = std::collections::HashSet::new();
    for method in methods {
        for parameter in &method.params {
            if parameter.direction != ParamDirection::In {
                continue;
            }
            if context.is_known_delegate(&parameter.typ) {
                result.insert(context.identity_for_type(&parameter.typ));
            }
        }
    }
    result
}

pub(crate) fn collect_callable_delegate_names(
    methods: &[crate::meta::MethodMeta],
    generic_args: &[crate::types::TypeMeta],
    context: &PythonProjectionContext,
) -> std::collections::HashSet<PythonTypeIdentity> {
    fn collect(
        typ: &crate::types::TypeMeta,
        context: &PythonProjectionContext,
        result: &mut std::collections::HashSet<PythonTypeIdentity>,
    ) {
        use crate::types::TypeMeta;
        if context.is_callable_delegate(typ) {
            result.insert(context.identity_for_type(typ));
            return;
        }
        match typ {
            TypeMeta::Array(inner)
            | TypeMeta::AsyncOperation(inner)
            | TypeMeta::AsyncActionWithProgress(inner) => collect(inner, context, result),
            TypeMeta::AsyncOperationWithProgress(result_type, progress) => {
                collect(result_type, context, result);
                collect(progress, context, result);
            }
            TypeMeta::Parameterized { args, .. } => {
                for argument in args {
                    collect(argument, context, result);
                }
            }
            _ => {}
        }
    }

    let mut result = std::collections::HashSet::new();
    for method in methods {
        for parameter in &method.params {
            collect(&parameter.typ, context, &mut result);
        }
        if let Some(return_type) = &method.return_type {
            collect(return_type, context, &mut result);
        }
    }
    for argument in generic_args {
        collect(argument, context, &mut result);
    }
    result
}

pub fn package_structs(
    classes: &[crate::meta::ClassMeta],
    interfaces: &[crate::meta::InterfaceMeta],
) -> Vec<crate::types::TypeMeta> {
    package_structs_with_explicit(classes, interfaces, &[])
}

pub fn package_structs_with_explicit(
    classes: &[crate::meta::ClassMeta],
    interfaces: &[crate::meta::InterfaceMeta],
    explicit_structs: &[crate::types::TypeMeta],
) -> Vec<crate::types::TypeMeta> {
    use crate::codegen::winrt::shared::structs::{
        collect_used_structs_from_class_and_callbacks, collect_used_structs_from_type,
    };
    use crate::types::TypeMeta;
    use std::collections::{BTreeMap, HashSet};

    let mut explicit_collected = Vec::new();
    let mut seen = HashSet::new();
    for typ in explicit_structs {
        collect_used_structs_from_type(typ, &mut seen, &mut explicit_collected);
    }

    let mut structs = BTreeMap::new();
    for typ in classes
        .iter()
        .flat_map(collect_used_structs_from_class_and_callbacks)
        .chain(
            interfaces
                .iter()
                .flat_map(shared::collect_python_iface_used_structs),
        )
        .chain(explicit_collected)
    {
        if let TypeMeta::Struct {
            namespace, name, ..
        } = &typ
        {
            structs
                .entry((namespace.clone(), name.clone()))
                .or_insert(typ);
        }
    }
    structs.into_values().collect()
}

pub fn package_struct_identities(
    classes: &[crate::meta::ClassMeta],
    interfaces: &[crate::meta::InterfaceMeta],
) -> Vec<(String, String)> {
    package_structs(classes, interfaces)
        .into_iter()
        .filter_map(|typ| match typ {
            crate::types::TypeMeta::Struct {
                namespace, name, ..
            } => Some((namespace, name)),
            _ => None,
        })
        .collect()
}

pub fn validate_struct_symbol_uniqueness(
    classes: &[crate::meta::ClassMeta],
    interfaces: &[crate::meta::InterfaceMeta],
) -> Result<(), String> {
    validate_struct_symbol_uniqueness_with_explicit(classes, interfaces, &[])
}

pub fn validate_struct_symbol_uniqueness_with_explicit(
    classes: &[crate::meta::ClassMeta],
    interfaces: &[crate::meta::InterfaceMeta],
    explicit_structs: &[crate::types::TypeMeta],
) -> Result<(), String> {
    use crate::codegen::winrt::shared::structs::{
        collect_used_structs_from_class_and_callbacks, collect_used_structs_from_struct,
    };
    use crate::types::TypeMeta;
    use std::collections::BTreeMap;

    fn validate(owner: &str, structs: impl IntoIterator<Item = TypeMeta>) -> Result<(), String> {
        let mut identities = BTreeMap::<String, String>::new();
        for typ in structs {
            let TypeMeta::Struct {
                namespace, name, ..
            } = typ
            else {
                continue;
            };
            let full_name = format!("{namespace}.{name}");
            if let Some(existing) = identities.insert(name.clone(), full_name.clone())
                && existing != full_name
            {
                return Err(format!(
                    "Python generation cannot safely emit `{owner}` because `{existing}` and \
                     `{full_name}` both require the struct symbols `{name}`, `_{name}_TYPE`, \
                     `_pack_{snake}`, and `_unpack_{snake}`",
                    snake = to_snake_case_filename(&name),
                ));
            }
        }
        Ok(())
    }

    for class in classes {
        validate(
            &class.full_name,
            collect_used_structs_from_class_and_callbacks(class),
        )?;
    }
    for interface in interfaces {
        validate(
            &format!("{}.{}", interface.namespace, interface.name),
            shared::collect_python_iface_used_structs(interface),
        )?;
    }
    for typ in package_structs_with_explicit(classes, interfaces, explicit_structs) {
        let TypeMeta::Struct {
            namespace, name, ..
        } = &typ
        else {
            continue;
        };
        let mut dependencies = vec![typ.clone()];
        dependencies.extend(collect_used_structs_from_struct(&typ));
        validate(&format!("{namespace}.{name}"), dependencies)?;
    }
    Ok(())
}
