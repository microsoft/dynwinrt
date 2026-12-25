// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Build projected IR from parsed WinRT metadata.
//!
//! All projection decisions — naming, type mapping, async detection, event
//! pairing, import classification, IStringable/IClosable detection — happen
//! here. The renderers consume the IR and only format.

mod collections;
mod constructors;
mod methods;
mod structs;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::codegen::winrt::extensions::winui::{self, WinUiAbiType};
use crate::meta::{
    ClassMeta, InterfaceMeta, MethodMeta, PIID_IMAP, PIID_IOBSERVABLE_MAP, PIID_IOBSERVABLE_VECTOR,
    PIID_IVECTOR, ParamDirection,
};
use crate::types::{TypeKind, TypeMeta};

thread_local! {
    static RUNTIME_IMPORT_NAME: RefCell<String> = RefCell::new("@microsoft/dynwinrt".into());
}

/// Set the runtime package import name used in generated JS/TS files.
/// Must be called before any `project_*` functions.
pub fn set_import_name(name: &str) {
    RUNTIME_IMPORT_NAME.with(|n| *n.borrow_mut() = name.to_string());
}

pub fn get_import_name() -> String {
    RUNTIME_IMPORT_NAME.with(|n| n.borrow().clone())
}

use crate::codegen::winrt::shared::imports::{
    NO_DEFERRED, collect_iface_type_imports, collect_type_imports, fill_array_output_index,
    fill_array_uses_retval_count, get_in_params, ireference_inner_type, method_abi_output_count,
};
use crate::codegen::winrt::shared::structs::{
    collect_used_structs_from_class, collect_used_structs_from_iface,
    collect_used_structs_from_struct,
};

use super::input::CollectionInput;
use super::ir::*;
use super::method::{
    ts_array_element_type, ts_array_type, ts_identity_input_type, ts_param_type_dts_with_elements,
    ts_param_type_safe, ts_reference_input_type, ts_return_type_safe,
};
use super::naming::{capitalize, infer_const_type, to_camel_case};
use super::signature::{
    REF_MARKER_PREFIX, REF_MARKER_SUFFIX, array_element_kind, build_args_expr,
    build_args_expr_for_method, build_args_expr_owned, build_args_expr_owned_for_method,
    collect_runtime_class_iid_consts, convert_array_return, convert_return, enum_type_export_name,
    format_enum_type_expr, generate_interface_registration, interface_method_accessor,
    interface_method_call, interface_mixin_export_name, is_identity_lookup_param, js_argument_kind,
    lifetime_marker, normalize_unsigned_flags, normalize_unsigned_flags_array,
    params_need_owned_inputs, params_need_owned_inputs_for_method, ref_marker,
    shared_interface_registration, ts_dynwinrt_type, type_contains_ibuffer_input,
    type_needs_owned_identity_inputs, type_needs_owned_inputs, wrap_arg, wrap_identity_arg,
    wrap_owned_arg, wrap_owned_identity_arg,
};

fn visit_projected_generics(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    names: &mut HashSet<String>,
) {
    match typ {
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } => {
            names.insert(context.projected_parameterized_name(namespace, name, piid, args));
            if let Some(TypeMeta::Parameterized {
                namespace,
                name,
                piid,
                args,
            }) = CollectionInput::map_view_source(typ)
            {
                names.insert(context.projected_parameterized_name(&namespace, &name, &piid, &args));
            }
            for argument in args {
                visit_projected_generics(context, argument, names);
            }
        }
        TypeMeta::AsyncOperation(inner)
        | TypeMeta::AsyncActionWithProgress(inner)
        | TypeMeta::Array(inner) => visit_projected_generics(context, inner, names),
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            visit_projected_generics(context, result, names);
            visit_projected_generics(context, progress, names);
        }
        TypeMeta::Struct { fields, .. } => {
            for field in fields {
                visit_projected_generics(context, &field.typ, names);
            }
        }
        _ => {}
    }
}

fn collect_used_generics_from_methods<'a>(
    context: &JavaScriptProjectionContext,
    methods: impl IntoIterator<Item = &'a MethodMeta>,
) -> Vec<String> {
    let mut names = HashSet::new();
    for method in methods {
        for parameter in &method.params {
            visit_projected_generics(context, &parameter.typ, &mut names);
        }
        if let Some(return_type) = &method.return_type {
            visit_projected_generics(context, return_type, &mut names);
        }
    }
    let mut names = names.into_iter().collect::<Vec<_>>();
    names.sort();
    names
}

fn interface_generics(context: &JavaScriptProjectionContext, iface: &InterfaceMeta) -> Vec<String> {
    collect_used_generics_from_methods(
        context,
        iface.methods.iter().chain(
            iface
                .implementation_metadata
                .delegates
                .iter()
                .map(|d| &d.invoke),
        ),
    )
}

#[cfg(test)]
mod generic_dependency_tests {
    use super::*;
    use crate::meta::{ParamMeta, WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE};

    #[test]
    fn nested_map_views_collect_both_argument_branches_and_deduplicate_names() {
        let context = JavaScriptProjectionContext::default();
        let view = |args| TypeMeta::Parameterized {
            namespace: WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
            name: "IMapView".into(),
            piid: PIID_IMAP_VIEW.into(),
            args,
        };
        let number_args = vec![TypeMeta::String, TypeMeta::U32];
        let string_args = vec![TypeMeta::String, TypeMeta::String];
        let outer_args = vec![view(number_args.clone()), view(string_args.clone())];
        let nested = view(outer_args.clone());
        let method = MethodMeta {
            params: vec![ParamMeta {
                name: "value".into(),
                typ: nested.clone(),
                direction: ParamDirection::In,
            }],
            return_type: Some(nested),
            ..Default::default()
        };
        let actual = collect_used_generics_from_methods(&context, &[method]);
        let mut expected = Vec::new();
        for args in [number_args, string_args, outer_args] {
            for (name, piid) in [("IMapView", PIID_IMAP_VIEW), ("IMap", PIID_IMAP)] {
                expected.push(context.projected_parameterized_name(
                    WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE,
                    name,
                    piid,
                    &args,
                ));
            }
        }
        expected.sort();
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 6);
    }

    #[test]
    fn delegate_projection_emits_deterministic_sorted_sibling_imports() {
        let context = JavaScriptProjectionContext::default();
        let make_class = |name: &str| TypeMeta::RuntimeClass {
            namespace: "Example.Ui".into(),
            name: name.into(),
            default_interface: None,
        };
        let iface = InterfaceMeta {
            namespace: "Example.Ui".into(),
            name: "TwoArgHandler".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
            methods: vec![
                MethodMeta {
                    name: ".ctor".into(),
                    ..Default::default()
                },
                MethodMeta {
                    name: "Invoke".into(),
                    vtable_index: 3,
                    params: vec![
                        ParamMeta {
                            name: "z".into(),
                            typ: make_class("Zebra"),
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "a".into(),
                            typ: make_class("Alpha"),
                            direction: ParamDirection::In,
                        },
                        ParamMeta {
                            name: "m".into(),
                            typ: make_class("Middle"),
                            direction: ParamDirection::In,
                        },
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let known = HashSet::from(["Alpha".into(), "Middle".into(), "Zebra".into()]);
        let expected = vec!["./Alpha.js", "./Middle.js", "./Zebra.js"];
        for _ in 0..16 {
            let projected =
                project_delegate(&context, &iface, &known, &HashMap::new(), &HashMap::new());
            let sibling_imports: Vec<&str> = projected
                .imports
                .iter()
                .filter(|imp| !imp.is_runtime_package && !imp.dts_only)
                .map(|imp| imp.from.as_str())
                .collect();
            assert_eq!(sibling_imports, expected);
        }
    }
}

fn collect_used_generics_from_class(
    context: &JavaScriptProjectionContext,
    class: &ClassMeta,
) -> Vec<String> {
    let mut names = HashSet::new();
    let overridable_methods = class
        .is_composable()
        .then(|| {
            class.overridable_interfaces.iter().flat_map(|iface| {
                iface.methods.iter().chain(
                    iface
                        .implementation_metadata
                        .delegates
                        .iter()
                        .map(|d| &d.invoke),
                )
            })
        })
        .into_iter()
        .flatten();
    for method in class
        .all_interfaces()
        .flat_map(|interface| &interface.methods)
        .chain(overridable_methods)
    {
        for parameter in &method.params {
            visit_projected_generics(context, &parameter.typ, &mut names);
        }
        if let Some(return_type) = &method.return_type {
            visit_projected_generics(context, return_type, &mut names);
        }
    }
    let mut names = names.into_iter().collect::<Vec<_>>();
    names.sort();
    names
}
use super::JavaScriptProjectionContext;
use super::structs::{struct_field_getter, struct_field_setter, ts_struct_field_type};

#[derive(Clone, Copy)]
pub(super) enum InvokeTarget<'a> {
    /// Borrowed target expression that must not be released.
    Borrowed(&'a str),
    StaticFactory(&'a str),
    BoundFactory(&'a str),
    /// Temporary `this._obj.cast(IID_...)` target released in `finally`.
    TemporaryCast {
        iid_const: &'a str,
    },
}

impl<'a> InvokeTarget<'a> {
    pub(super) fn obj_expr(self) -> &'a str {
        match self {
            Self::Borrowed(expr) => expr,
            Self::StaticFactory(_) => "__factory",
            Self::BoundFactory(_) => "",
            Self::TemporaryCast { .. } => "__target",
        }
    }

    pub(super) fn cast_iid(self) -> Option<String> {
        match self {
            Self::Borrowed(_) | Self::StaticFactory(_) | Self::BoundFactory(_) => None,
            Self::TemporaryCast { iid_const } => Some(iid_const.to_string()),
        }
    }

    fn method_call(self, iface_var: &str, slot: usize) -> String {
        match self {
            Self::BoundFactory(accessor) => format!("{accessor}({slot})"),
            _ => interface_method_call(iface_var, slot),
        }
    }

    fn receiver_prefix(self) -> String {
        match self {
            Self::BoundFactory(_) => String::new(),
            _ => format!("{}, ", self.obj_expr()),
        }
    }

    fn scoped(self, expr: String) -> String {
        match self {
            Self::StaticFactory(accessor) => format!("{accessor}(__factory => {expr})"),
            _ => expr,
        }
    }

    fn scoped_setter(self, line: String) -> String {
        match self {
            Self::StaticFactory(_) => format!("{};", self.scoped(format!("{{ {line} }}"))),
            _ => line,
        }
    }

    fn event_target(self) -> &'a str {
        match self {
            Self::StaticFactory(accessor) | Self::BoundFactory(accessor) => accessor,
            _ => self.obj_expr(),
        }
    }
}

// `$` separates generated bindings from WinRT identifiers, including those
// that already begin with underscores.
fn factory_binding_name(class: &ClassMeta, key: &str) -> String {
    format!("_fb${}${key}", class.name)
}

fn is_composable_factory(class: &ClassMeta, iface: &InterfaceMeta) -> bool {
    use crate::meta::ConstructorKind;
    class.constructors.iter().any(|ctor| {
        matches!(
            ctor.kind,
            ConstructorKind::PublicComposition | ConstructorKind::ProtectedComposition
        ) && ctor
            .factory_interface
            .as_ref()
            .is_some_and(|r| r.name == iface.name && r.namespace == iface.namespace)
    })
}

use collections::{
    project_collection_create, project_collection_helpers, should_skip_raw_collection_method,
};
use constructors::{default_activation_method_name, project_constructor};
use methods::{project_factory_method, project_instance_method, project_static_method};
use structs::project_structs_or_imports;

// ======================================================================
// PIIDs of well-known collection interfaces
// ======================================================================
const PIID_IVECTOR_VIEW: &str = "bbe1fa4c-b0e3-4583-baef-1f1b2e483e56";
const PIID_IITERATOR: &str = "6a79e863-4300-459a-9966-cbb660963ee1";
const PIID_IITERABLE: &str = "faa585ea-6214-4217-afda-7f46de5869b3";
const PIID_IMAP_VIEW: &str = "e480ce40-a338-4ada-adcf-272272e48cb9";
const ICLOSABLE_IID: &str = "30d5a829-7fa4-4026-83bb-d75bae4ea99e";
const ISTRINGABLE_IID: &str = "96369f54-8eb6-48f0-abce-c1b211e627c3";
const IPROPERTY_VALUE_IID: &str = "4bd682dd-7554-40e9-9a9b-82654ede7e62";

fn project_ibuffer_members(projected_name: &str, from_buffer_expr: &str) -> [ProjectedMember; 3] {
    let from_buffer = ProjectedMember::Method(ProjectedMethod {
        name: "fromBuffer".into(),
        doc: Some(DocInfo {
            summary: Some(
                "Create an owned IBuffer by copying a Node.js Buffer or Uint8Array.".into(),
            ),
            deprecated: None,
            returns: None,
            params: vec![("data".into(), "Bytes to copy into the new IBuffer.".into())],
        }),
        params: vec![ProjectedParam {
            name: "data".into(),
            ts_type: "Parameters<typeof DynWinRtValue.fromBuffer>[0]".into(),
            optional: false,
            delegate_wrap: None,
        }],
        argument_kinds: vec![Some(JsArgumentKind::ByteArray)],
        return_type: projected_name.into(),
        async_kind: AsyncKind::None,
        is_static: true,
        invoke_expr: String::new(),
        sync_return_expr: Some(from_buffer_expr.into()),
        async_convert_v: None,
        progress_convert: None,
        is_void: false,
        array_return_expr: None,
        delegate_wraps: vec![],
        js_only: false,
        overload_of: None,
        target_cast_iid: None,
    });
    let to_buffer = ProjectedMember::Method(ProjectedMethod {
        name: "toBuffer".into(),
        doc: Some(DocInfo {
            summary: Some(
                "Copy this IBuffer's initialized bytes into a new Node.js Buffer.".into(),
            ),
            deprecated: None,
            returns: None,
            params: vec![],
        }),
        params: vec![],
        argument_kinds: vec![],
        return_type: "ReturnType<DynWinRtValue['toBuffer']>".into(),
        async_kind: AsyncKind::None,
        is_static: false,
        invoke_expr: String::new(),
        sync_return_expr: Some("this._obj.toBuffer()".into()),
        async_convert_v: None,
        progress_convert: None,
        is_void: false,
        array_return_expr: None,
        delegate_wraps: vec![],
        js_only: false,
        overload_of: None,
        target_cast_iid: None,
    });
    [
        from_buffer,
        to_buffer,
        ProjectedMember::WithByteView(ByteViewKind::IBuffer),
    ]
}

fn project_winui_abi_types(types: &[WinUiAbiType]) -> String {
    types
        .iter()
        .map(|typ| match typ {
            WinUiAbiType::Object => "DynWinRtType.object()",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn interface_iid_rhs(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
) -> Option<String> {
    if let Some(ref piid) = iface.generic_piid {
        let args = iface
            .generic_args
            .iter()
            .map(|typ| ts_dynwinrt_type(context, typ))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "DynWinRtType.parameterized(WinGuid.parse('{}'), [{}]).iid()",
            piid, args
        ))
    } else if !iface.iid.is_empty() {
        Some(format!("WinGuid.parse('{}')", iface.iid))
    } else {
        None
    }
}

// ======================================================================
// Top-level projection functions
// ======================================================================

pub(super) const UNSUPPORTED_DELEGATE_SIG: &str = "(...args: never[]) => never";

pub(super) fn is_supported_delegate_sig(sig: &str) -> bool {
    sig != UNSUPPORTED_DELEGATE_SIG
}

pub(super) fn is_projected_delegate_type(
    context: &JavaScriptProjectionContext,
    typ: Option<&TypeMeta>,
    delegate_names: &HashSet<String>,
) -> bool {
    let Some(typ) = typ else {
        return false;
    };
    if context.delegate_name(typ).is_some() {
        return true;
    }
    match typ {
        TypeMeta::Interface { name, .. } => delegate_names.contains(name),
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } => delegate_names
            .contains(&context.projected_parameterized_name(namespace, name, piid, args)),
        _ => false,
    }
}

pub(super) fn supported_delegate_name(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> Option<String> {
    let name = match typ {
        TypeMeta::Delegate { name, .. } if delegate_names.contains(name) => name.clone(),
        TypeMeta::Interface { name, .. } if delegate_names.contains(name) => name.clone(),
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } => {
            let projected = context.projected_parameterized_name(namespace, name, piid, args);
            if delegate_names.contains(&projected) {
                projected
            } else {
                return None;
            }
        }
        _ => return None,
    };
    delegate_sigs
        .get(&name)
        .is_some_and(|sig| is_supported_delegate_sig(sig))
        .then_some(name)
}

pub(super) fn collection_input_ts(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    if let Some(name) = supported_delegate_name(context, typ, delegate_names, delegate_sigs) {
        let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
        return format!("{callable} | DynWinRtValue | null");
    }
    if is_projected_delegate_type(context, Some(typ), delegate_names) {
        return "DynWinRtValue | null".into();
    }
    ts_reference_input_type(context, typ, known_types)
}

pub(super) fn collection_identity_input_ts(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    if let Some(name) = supported_delegate_name(context, typ, delegate_names, delegate_sigs) {
        let callable = context.delegate_helper_name(&name, "delegate-callable", "Callable");
        return format!("{callable} | DynWinRtValue | null");
    }
    if is_projected_delegate_type(context, Some(typ), delegate_names) {
        return "DynWinRtValue | null".into();
    }
    ts_identity_input_type(context, typ, known_types)
}

pub(super) fn projected_param_type_dts(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> String {
    ts_param_type_dts_with_elements(
        context,
        typ,
        known_types,
        |key| {
            collection_identity_input_ts(context, key, known_types, delegate_names, delegate_sigs)
        },
        |element| collection_input_ts(context, element, known_types, delegate_names, delegate_sigs),
    )
}

// Build TypeScript callback signatures and referenced type names, both keyed by delegate name.
pub fn build_delegate_signatures(
    context: &JavaScriptProjectionContext,
    all_interfaces: &[InterfaceMeta],
    delegate_type_names: &HashSet<String>,
    known_types: &HashSet<String>,
) -> (HashMap<String, String>, HashMap<String, Vec<String>>) {
    let mut sigs = HashMap::new();
    let mut refs = HashMap::new();
    for i in all_interfaces.iter().filter(|i| i.is_delegate()) {
        let callback = super::implementation::delegate_callback_type(
            context,
            i,
            known_types,
            delegate_type_names,
        )
        .unwrap_or_else(|_| UNSUPPORTED_DELEGATE_SIG.into());
        let mut ref_types: Vec<String> = collect_iface_type_imports(i)
            .into_iter()
            .map(|reference| reference.name)
            .chain(interface_generics(context, i))
            .filter(|name| {
                known_types.contains(name) && name != &i.name && !delegate_type_names.contains(name)
            })
            .collect();
        ref_types.sort();
        ref_types.dedup();
        // Mark delegates whose signature references inline structs with a sentinel
        // only when needed by event overload inlining: we store struct names as
        // non-type refs only if not already defined. Here keep `refs` strictly to
        // importable types; `project_event_add` checks struct safety via delegate_sigs.
        sigs.insert(i.name.clone(), callback);
        refs.insert(i.name.clone(), ref_types);
    }
    (sigs, refs)
}

/// Project a single RuntimeClass into a ProjectedFile.
pub fn project_class(
    context: &JavaScriptProjectionContext,
    class: &ClassMeta,
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    shared_iids: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_sig_refs: &HashMap<String, Vec<String>>,
) -> ProjectedFile {
    let used_structs = collect_used_structs_from_class(class);
    let scoped = context.with_flags_scope(
        &class.name,
        &class
            .all_interfaces()
            .chain(class.overridable_interfaces.iter())
            .collect::<Vec<_>>(),
        known_types,
    );
    let context = &scoped;
    let winui_bootstrap = winui::resolve_application_bootstrap(class, known_types);
    let supports_unpackaged_xaml =
        winui_bootstrap.is_some_and(|bootstrap| bootstrap.supports_unpackaged_resources);

    // Collect delegate names only from interfaces of THIS class (not the entire batch)
    // for delegate imports; but also include global delegate_type_names for type filtering
    let mut delegate_names: HashSet<String> = HashSet::new();
    let mut runtime_delegate_names: HashSet<String> = HashSet::new();
    let mut output_delegate_names: HashSet<String> = HashSet::new();
    let mut container_input_delegate_names: HashSet<String> = HashSet::new();
    let all_ifaces: Vec<&InterfaceMeta> = class.all_interfaces().collect();
    for iface in &all_ifaces {
        collect_known_delegate_names_from_methods(
            context,
            &iface.methods,
            delegate_type_names,
            &mut delegate_names,
        );
        collect_runtime_delegate_names_from_methods(
            context,
            &iface.methods,
            delegate_type_names,
            delegate_sigs,
            &mut runtime_delegate_names,
        );
        collect_output_delegate_names_from_methods(
            context,
            &iface.methods,
            delegate_type_names,
            delegate_sigs,
            &mut output_delegate_names,
        );
        collect_container_input_delegate_names_from_methods(
            context,
            &iface.methods,
            delegate_type_names,
            delegate_sigs,
            &mut container_input_delegate_names,
        );
        for arg in &iface.generic_args {
            collect_known_delegate_names_from_type(
                context,
                arg,
                delegate_type_names,
                &mut delegate_names,
            );
            collect_output_delegate_names_from_type(
                context,
                arg,
                delegate_type_names,
                delegate_sigs,
                &mut output_delegate_names,
            );
        }
    }
    // All known delegate type names (used to filter type imports — delegates typed as Interface
    // in parameter metadata must not be imported as regular type imports)
    let all_delegate_names: HashSet<String> =
        delegate_names.union(delegate_type_names).cloned().collect();

    // Build imports
    let mut imports = Vec::new();

    // Runtime import
    let has_structs = !used_structs.is_empty();
    let mut runtime_import = build_runtime_import(context, has_structs);
    if supports_unpackaged_xaml {
        runtime_import.symbols.extend([
            "getWinappsdkResourcePriPath".into(),
            "hasPackageIdentity".into(),
        ]);
    }
    imports.push(runtime_import);
    imports.push(build_runtime_dts_import(context));

    // Collection generics imports
    let mut imported_names: HashSet<String> = HashSet::new();
    let collection_names = collect_used_generics_from_class(context, class);
    for cname in &collection_names {
        if !all_delegate_names.contains(cname) {
            imports.push(ProjectedImport {
                symbols: vec![cname.clone()],
                from: format!("./{}.js", cname),
                runtime_only: false,
                dts_only: false,
                is_runtime_package: false,
            });
            imported_names.insert(cname.clone());
        }
    }

    // Input delegates need their creation helper; output delegates need FromValue.
    let mut sorted_delegates: Vec<_> = runtime_delegate_names.iter().collect();
    sorted_delegates.sort();
    for dname in &sorted_delegates {
        imports.push(ProjectedImport {
            symbols: vec![context.delegate_helper_name(dname, "delegate-create", "Create")],
            from: format!("./{}.js", dname),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
        // DTS-only: import the delegate callback and callable type aliases
        if delegate_sigs.contains_key(*dname) {
            let callable = context.delegate_helper_name(dname, "delegate-callable", "Callable");
            imports.push(ProjectedImport {
                symbols: vec![dname.to_string(), callable],
                from: format!("./{}.js", dname),
                runtime_only: false,
                dts_only: true,
                is_runtime_package: false,
            });
        }
    }
    let mut sorted_output_delegates: Vec<_> = output_delegate_names.iter().collect();
    sorted_output_delegates.sort();
    for dname in &sorted_output_delegates {
        imports.push(ProjectedImport {
            symbols: vec![context.delegate_helper_name(dname, "delegate-wrap", "FromValue")],
            from: format!("./{}.js", dname),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
        let callable = context.delegate_helper_name(dname, "delegate-callable", "Callable");
        imports.push(ProjectedImport {
            symbols: vec![callable],
            from: format!("./{}.js", dname),
            runtime_only: false,
            dts_only: true,
            is_runtime_package: false,
        });
    }
    let mut sorted_container_input_delegates: Vec<_> = container_input_delegate_names
        .iter()
        .filter(|dname| {
            !runtime_delegate_names.contains(*dname) && !output_delegate_names.contains(*dname)
        })
        .collect();
    sorted_container_input_delegates.sort();
    for dname in sorted_container_input_delegates {
        let callable = context.delegate_helper_name(dname, "delegate-callable", "Callable");
        imports.push(ProjectedImport {
            symbols: vec![callable],
            from: format!("./{}.js", dname),
            runtime_only: false,
            dts_only: true,
            is_runtime_package: false,
        });
    }

    // Type imports
    let type_imports = collect_type_imports(class);
    let mut sorted_imports: Vec<_> = type_imports.iter().collect();
    sorted_imports
        .sort_by(|a, b| (&a.namespace, &a.name, &a.kind).cmp(&(&b.namespace, &b.name, &b.kind)));
    for r in &sorted_imports {
        // Never emit an import from the file that's currently being generated.
        // `collect_type_imports` runs with `include_self_interfaces: true` so
        // the class's own primary interface (which shares the class name) can
        // appear here; letting it through emits `import { X } from './X.js'`
        // in `X.js`, which ESM treats as a duplicate identifier at parse time.
        if r.name == class.name {
            continue;
        }
        if known_types.contains(&r.name) && !all_delegate_names.contains(&r.name) {
            imports.push(format_type_import_projected(&r.name, r.kind));
            imported_names.insert(r.name.clone());
            if r.kind == TypeKind::Interface {
                imported_names.insert(format!("IID_{}", r.name));
            }
        } else if all_delegate_names.contains(&r.name)
            && delegate_sigs.contains_key(&r.name)
            && !delegate_names.contains(&r.name)
        {
            // Delegate typed as Interface in params — add DTS-only type import
            imports.push(ProjectedImport {
                symbols: vec![r.name.clone()],
                from: format!("./{}.js", r.name),
                runtime_only: false,
                dts_only: true,
                is_runtime_package: false,
            });
            imported_names.insert(r.name.clone());
        }
    }

    if let Some(bootstrap) = winui_bootstrap {
        let spec = bootstrap.spec;
        let mut names = vec![spec.metadata_provider.name, spec.controls_resources.name];
        if bootstrap.supports_unpackaged_resources {
            names.push(spec.resource_manager.name);
        }
        for name in names {
            if imported_names.insert(name.into()) {
                imports.push(format_type_import_projected(name, TypeKind::Class));
            }
        }
    }

    // Import shared required interfaces
    for req_iface in &class.required_interfaces {
        if req_iface.generic_piid.is_none()
            && !req_iface.iid.is_empty()
            && shared_iids.contains(&req_iface.iid)
            && !imported_names.contains(&req_iface.name)
        {
            imports.push(format_type_import_projected(
                &req_iface.name,
                TypeKind::Interface,
            ));
            imported_names.insert(req_iface.name.clone());
            imported_names.insert(format!("IID_{}", req_iface.name));
        }
    }

    // Import types referenced in delegate callback signatures (e.g. StreamedFileDataRequest)
    for dname in &sorted_delegates {
        if let Some(ref_types) = delegate_sig_refs.get(*dname) {
            for rt in ref_types {
                if !imported_names.contains(rt) && !delegate_names.contains(rt) && rt != &class.name
                {
                    imports.push(format_type_import_projected(rt, TypeKind::Class));
                    imported_names.insert(rt.clone());
                }
            }
        }
    }

    // Preemptive IClosable import: `close()` (added later) references
    // IClosable by name. Register the import here so the IID-const loop below
    // sees `IID_IClosable` in `imported_names` and skips declaring it,
    // avoiding a duplicate identifier in single-class emission.
    let iclosable_name = class
        .required_interfaces
        .iter()
        .find(|interface| interface.iid == ICLOSABLE_IID)
        .map(|interface| interface.name.clone());
    if let Some(name) = &iclosable_name
        && class.name != *name
        && !imported_names.contains(name)
    {
        imports.push(format_type_import_projected(name, TypeKind::Interface));
        imported_names.insert(name.clone());
        imported_names.insert(format!("IID_{name}"));
    }

    // IID consts(private, for class-internal use)
    let mut iid_consts: Vec<ProjectedIidConst> = Vec::new();
    let mut all_class_ifaces: Vec<&InterfaceMeta> = class.all_interfaces().collect();
    if class.is_composable() {
        all_class_ifaces.extend(class.overridable_interfaces.iter());
    }
    let mut declared_iids: HashSet<String> = HashSet::new();
    for iface in &all_class_ifaces {
        let iid_name = format!("IID_{}", iface.name);
        let Some(rhs_expr) = interface_iid_rhs(context, iface) else {
            continue;
        };
        if declared_iids.contains(&iid_name) {
            continue;
        }
        if imported_names.contains(&iid_name) {
            continue;
        }
        iid_consts.push(ProjectedIidConst {
            name: iid_name.clone(),
            rhs_expr,
            ts_type: "WinGuid".into(),
            exported: false,
        });
        declared_iids.insert(iid_name);
    }
    // Export `IID_<ClassName>` = default interface's IID, so downstream files that
    // reference the class via a synthesized Interface typeref (e.g.
    // `import { IID_UIElement, UIElement } from './UIElement.js'`) resolve to a
    // valid COM QueryInterface IID. Without this, ESM import fails with
    // "does not provide an export named IID_<ClassName>".
    if let Some(ref di) = class.default_interface {
        if di.name != class.name {
            let alias_name = format!("IID_{}", class.name);
            if let Some(rhs_expr) = interface_iid_rhs(context, di)
                && !declared_iids.contains(&alias_name)
                && !imported_names.contains(&alias_name)
            {
                iid_consts.push(ProjectedIidConst {
                    name: alias_name.clone(),
                    rhs_expr,
                    ts_type: "WinGuid".into(),
                    exported: true,
                });
                declared_iids.insert(alias_name);
            }
        }
    }
    let mut argument_iids = Vec::new();
    for iface in &all_class_ifaces {
        for method in &iface.methods {
            for parameter in &method.params {
                if parameter.direction == ParamDirection::In {
                    collect_runtime_class_iid_consts(context, &parameter.typ, &mut argument_iids);
                }
            }
        }
    }
    argument_iids.sort();
    argument_iids.dedup();
    for (name, iid_expr) in argument_iids {
        if declared_iids.insert(name.clone()) && !imported_names.contains(&name) {
            iid_consts.push(ProjectedIidConst {
                name,
                rhs_expr: iid_expr,
                ts_type: "WinGuid".into(),
                exported: false,
            });
        }
    }

    // Interface registrations
    let mut registrations = Vec::new();
    // Track already-emitted registration variable names so we never emit the
    // same `_IFoo` block twice — this defends against class metadata that
    // lists the same interface (e.g. `IFrameworkView`) as both the class's
    // default interface *and* one of its required interfaces (a well-known
    // pattern in `Windows.ApplicationModel.Core`).
    let mut emitted_reg_vars: HashSet<String> = HashSet::new();
    let push_registration = |registrations: &mut Vec<ProjectedRegistration>,
                             emitted: &mut HashSet<String>,
                             iface: &InterfaceMeta| {
        let var_name = format!("_{}", iface.name);
        if !emitted.insert(var_name.clone()) {
            return;
        }
        if iface.name != class.name && context.can_reuse_shared_interface_registration(iface) {
            registrations.push(shared_interface_registration(&iface.name));
        } else {
            registrations.push(generate_interface_registration(
                context, iface, &var_name, false,
            ));
        }
    };
    if let Some(ref iface) = class.default_interface {
        push_registration(&mut registrations, &mut emitted_reg_vars, iface);
    }
    for iface in &class.factory_interfaces {
        push_registration(&mut registrations, &mut emitted_reg_vars, iface);
    }
    for iface in &class.static_interfaces {
        push_registration(&mut registrations, &mut emitted_reg_vars, iface);
    }
    for iface in &class.required_interfaces {
        // Register locally regardless of shared/imported status — the flatten
        // step below references `_<InterfaceName>.method(...)` in every method
        // body, so the registration must exist in this file. `registerInterface`
        // is idempotent in the runtime (dedup by IID), so re-registering a
        // shared interface across files is safe.
        push_registration(&mut registrations, &mut emitted_reg_vars, iface);
    }
    // Struct helpers
    let structs = project_structs_or_imports(
        context,
        &class.name,
        &used_structs,
        known_types,
        &mut imports,
    );

    // Build class members
    let mut members = Vec::new();

    // Public activation constructor, protected composable constructor, or inaccessible constructor.
    let (projected_ctor, has_composable_ctor) =
        project_constructor(context, class, known_types, &delegate_names, delegate_sigs);
    members.push(ProjectedMember::Constructor(projected_ctor));
    let tracker = lifetime_marker("trackProjectedValue");
    let owned_obj = if let Some(ref iface) = class.default_interface {
        if iface.iid.is_empty() {
            format!("{}(obj, '{}')", tracker, class.name)
        } else {
            let caster = lifetime_marker("castProjectedValueOwned");
            format!("{}(obj, IID_{}, '{}')", caster, iface.name, class.name)
        }
    } else {
        format!("{}(obj, '{}')", tracker, class.name)
    };
    let borrowed_obj = if let Some(ref iface) = class.default_interface {
        if iface.iid.is_empty() {
            format!("{}(obj, '{}')", tracker, class.name)
        } else {
            let caster = lifetime_marker("castProjectedValueBorrowed");
            format!("{}(obj, IID_{}, '{}')", caster, iface.name, class.name)
        }
    } else {
        format!("{}(obj, '{}')", tracker, class.name)
    };
    members.push(ProjectedMember::FromNative {
        name: "_fromNative".into(),
        obj_expr: owned_obj,
    });
    if class.is_sealed
        && class
            .default_interface
            .as_ref()
            .is_some_and(|di| !di.iid.is_empty())
    {
        members.push(ProjectedMember::FromNative {
            name: "_fromNativeExact".into(),
            obj_expr: format!("{}(obj, '{}')", tracker, class.name),
        });
    }
    members.push(ProjectedMember::FromNative {
        name: "_fromNativeBorrowed".into(),
        obj_expr: borrowed_obj,
    });

    if crate::codegen::winrt::is_buffer_class(&class.namespace, &class.name) {
        members.extend(project_ibuffer_members(
            &class.name,
            &format!("{}._fromNative(DynWinRtValue.fromBuffer(data))", class.name),
        ));
    } else if crate::codegen::winrt::class_implements_memory_buffer(class) {
        members.push(ProjectedMember::WithByteView(ByteViewKind::MemoryBuffer));
    }

    // Default constructor (static create/createDefault)
    if class.has_default_constructor {
        let ctor_name = default_activation_method_name(class);
        let activate = format!("{}(6).invoke([])", factory_binding_name(class, "activate"));
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: ctor_name.into(),
            doc: Some(DocInfo {
                summary: Some(format!("Create a new `{}` instance.", class.name)),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![],
            argument_kinds: vec![],
            return_type: class.name.clone(),
            async_kind: AsyncKind::None,
            is_static: true,
            sync_return_expr: Some(format!("{}._fromNative({activate})", class.name)),
            invoke_expr: activate,
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    }

    // Factory methods
    let has_explicit_create_factory = class.factory_interfaces.iter().any(|iface| {
        iface.methods.iter().any(|m| {
            let camel = to_camel_case(&m.name);
            camel == "create"
        })
    });
    for iface in &class.factory_interfaces {
        for method in &iface.methods {
            let projected = project_factory_method(
                context,
                class,
                iface,
                method,
                known_types,
                &delegate_names,
                delegate_sigs,
            );
            members.push(projected.clone());

            // Composable factories commonly expose a no-argument
            // `CreateInstance` method. Preserve the real API shape
            // (`createInstance`) and add an ergonomic `create()` alias when
            // there is no other explicit `create` factory/default constructor.
            if !class.has_default_constructor
                && !has_explicit_create_factory
                && method.name == "CreateInstance"
                && get_in_params(method).is_empty()
            {
                if let ProjectedMember::Method(mut alias) = projected {
                    alias.name = "create".into();
                    alias.doc = Some(DocInfo {
                        summary: Some(format!(
                            "Create a new `{}` instance. Alias for `createInstance()`.",
                            class.name
                        )),
                        deprecated: None,
                        returns: None,
                        params: vec![],
                    });
                    alias.overload_of = None;
                    members.push(ProjectedMember::Method(alias));
                }
            }
        }
    }

    if let Some(bootstrap) = winui_bootstrap {
        let spec = bootstrap.spec;
        let launched_callback_types = project_winui_abi_types(spec.launched_callback_params);
        let unpackaged_resource_setup = if bootstrap.supports_unpackaged_resources {
            format!(
                "if (!hasPackageIdentity()) {{ const _resourceManager = {resource_manager}.createInstance(getWinappsdkResourcePriPath()); _app.onResourceManagerRequested((_sender, args) => {{ if (args === null) throw new Error('WinUI ResourceManagerRequested did not supply event arguments'); args.customResourceManager = _resourceManager; }}); }}",
                resource_manager = ref_marker(spec.resource_manager.name),
            )
        } else {
            String::new()
        };
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "createWithMetadataProvider".into(),
            doc: Some(DocInfo {
                summary: Some(
                    "Create a composed `Application` that exposes the supplied WinUI XAML metadata provider."
                        .into(),
                ),
                deprecated: None,
                returns: None,
                params: vec![(
                    "onLaunched".into(),
                    "Runs from `Application.OnLaunched`, when XAML resources and windows can be initialized."
                        .into(),
                )],
            }),
            params: vec![
                ProjectedParam {
                    name: "metadataProvider".into(),
                    ts_type: spec.metadata_provider.name.into(),
                    optional: false,
                    delegate_wrap: None,
                },
                ProjectedParam {
                    name: "onLaunched".into(),
                    ts_type: "() => void".into(),
                    optional: true,
                    delegate_wrap: None,
                },
            ],
            argument_kinds: vec![],
            return_type: class.name.clone(),
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "(() => {{ let _launchedOwner, _launched = null; try {{ if (onLaunched != null) {{ _launchedOwner = DynWinRtDelegate.create(WinGuid.parse('{callback_iid}'), [{callback_types}], onLaunched); _launched = _launchedOwner.toValue(); }} return {class_name}._fromNative(DynWinRtValue.createXamlApplication(_unwrap(metadataProvider), _launched)); }} finally {{ _launched?.release(); _launchedOwner?.release(); }} }})()",
                callback_iid = spec.launched_callback_iid,
                callback_types = launched_callback_types,
                class_name = class.name,
            )),
            async_convert_v: None,
            progress_convert: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
        let release = lifetime_marker("releaseProjected");
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "create".into(),
            doc: Some(DocInfo {
                summary: Some(
                    "Create a composed `Application`, configure unpackaged resource resolution, and install WinUI's default Fluent resources before the launch callback."
                        .into(),
                ),
                deprecated: None,
                returns: None,
                params: vec![(
                    "onLaunched".into(),
                    "Runs after `XamlControlsResources` has been added to the application resources."
                        .into(),
                )],
            }),
            params: vec![ProjectedParam {
                name: "onLaunched".into(),
                ts_type: "() => void".into(),
                optional: true,
                delegate_wrap: None,
            }],
            argument_kinds: vec![],
            return_type: class.name.clone(),
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "(() => {{ const _provider = {provider}.create(); let _resourcesInitialized = false; let _launchedOwner, _launchedValue; try {{ _launchedOwner = DynWinRtDelegate.create(WinGuid.parse('{callback_iid}'), [{callback_types}], () => {{ const _app = {class_name}.current; if (_app === null) throw new Error('WinUI Application.Current is unavailable during OnLaunched'); if (!_resourcesInitialized) {{ _app.resources.mergedDictionaries.append({resources}.create()); _resourcesInitialized = true; }} onLaunched?.(); }}); _launchedValue = _launchedOwner.toValue(); const _app = {class_name}._fromNative(DynWinRtValue.createXamlApplication(_unwrap(_provider), _launchedValue)); {unpackaged_resource_setup} return _app; }} finally {{ _launchedValue?.release(); _launchedOwner?.release(); {release}(_provider); }} }})()",
                callback_iid = spec.launched_callback_iid,
                callback_types = launched_callback_types,
                provider = ref_marker(spec.metadata_provider.name),
                resources = ref_marker(spec.controls_resources.name),
                class_name = class.name,
            )),
            async_convert_v: None,
            progress_convert: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    }

    // Static methods
    for iface in &class.static_interfaces {
        for method in &iface.methods {
            let Some(projected) = project_static_method(
                context,
                class,
                iface,
                method,
                known_types,
                &delegate_names,
                delegate_sigs,
            ) else {
                continue;
            };
            if winui::is_application(class) && method.name == "Start" {
                if let ProjectedMember::Method(projected_method) = &projected {
                    let mut scheduled = projected_method.clone();
                    scheduled.name = "startScheduled".into();
                    scheduled.return_type = "Promise<void>".into();
                    scheduled.async_kind = AsyncKind::None;
                    scheduled.is_void = false;
                    let invoke_expr =
                        scheduled
                            .invoke_expr
                            .replacen(".invoke(", ".invokeScheduled(", 1);
                    scheduled.invoke_expr = invoke_expr.clone();
                    scheduled.sync_return_expr = Some(invoke_expr);
                    scheduled.async_convert_v = None;
                    scheduled.progress_convert = None;
                    scheduled.array_return_expr = None;
                    scheduled.overload_of = None;
                    members.push(projected);
                    members.push(ProjectedMember::Method(scheduled));
                    continue;
                }
            }
            members.push(projected);
        }
    }

    // Expose `static from(obj)` on projectable runtime classes when non-colliding,
    // matching interfaces and `projectAs(obj, Class)` while enabling `elem.as(Class)`.
    let has_static_from_collision = members.iter().any(|m| match m {
        ProjectedMember::Method(pm) => pm.is_static && pm.name == "from",
        ProjectedMember::Property(pp) => pp.is_static && pp.name == "from",
        ProjectedMember::Event(pe) => {
            pe.is_static && (pe.subscribe_name == "from" || pe.unsubscribe_name == "from")
        }
        _ => false,
    });
    if !has_static_from_collision
        && class
            .default_interface
            .as_ref()
            .is_some_and(|di| !di.iid.is_empty())
    {
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "from".into(),
            doc: Some(DocInfo {
                summary: Some(
                    "Cast a raw WinRT object or projected wrapper to this runtime class (borrows the input)."
                        .into(),
                ),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![ProjectedParam {
                name: "obj".into(),
                ts_type: "DynWinRtValue | WinRtObject".into(),
                optional: false,
                delegate_wrap: None,
            }],
            argument_kinds: vec![],
            return_type: class.name.clone(),
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "{0}._fromNativeBorrowed(obj && (typeof obj === 'object' || typeof obj === 'function') && '_obj' in obj ? obj._obj : obj)",
                class.name
            )),
            async_convert_v: None,
            progress_convert: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    }

    // Instance methods (from default interface)
    if let Some(ref default_iface) = class.default_interface {
        let iface_var = format!("_{}", default_iface.name);
        for method in &default_iface.methods {
            if should_skip_raw_collection_method(default_iface, &method.name) {
                continue;
            }
            if let Some(m) = project_instance_method(
                context,
                &iface_var,
                InvokeTarget::Borrowed("this._obj"),
                method,
                known_types,
                &delegate_names,
                Some(default_iface),
                delegate_sigs,
            ) {
                members.push(m);
            }
        }
        project_collection_helpers(
            context,
            default_iface,
            known_types,
            &delegate_names,
            delegate_sigs,
            &mut members,
            &mut imports,
            &mut registrations,
            InvokeTarget::Borrowed("this._obj"),
        );
    }

    // Merge overload names in default interface members
    let mut interface_aliases = merge_overload_names(&mut members);

    // IClosable → close() + [Symbol.dispose]() (import already registered pre-emptively above)
    let is_closable = iclosable_name.is_some()
        || class
            .default_interface
            .as_ref()
            .is_some_and(|di| di.iid == ICLOSABLE_IID);
    if let Some(interface_name) = iclosable_name {
        members.push(ProjectedMember::Close { interface_name });
    }

    // IStringable → toString, toPrimitive, toStringTag
    let has_istringable = class
        .required_interfaces
        .iter()
        .any(|ri| ri.iid == ISTRINGABLE_IID);
    if has_istringable {
        let iface_name = class
            .required_interfaces
            .iter()
            .find(|ri| ri.iid == ISTRINGABLE_IID)
            .map(|ri| ri.name.clone())
            .unwrap_or_else(|| "IStringable".into());
        members.push(ProjectedMember::Symbol(ProjectedSymbol {
            kind: SymbolKind::ToString {
                iface_name: iface_name.clone(),
            },
            doc: None,
        }));
        members.push(ProjectedMember::Symbol(ProjectedSymbol {
            kind: SymbolKind::ToPrimitive,
            doc: None,
        }));
        members.push(ProjectedMember::Symbol(ProjectedSymbol {
            kind: SymbolKind::ToStringTag {
                tag: class.name.clone(),
            },
            doc: None,
        }));
    }

    // .as() method
    if !class.required_interfaces.is_empty() {
        members.push(ProjectedMember::AsCast);
    }

    let with_factory = lifetime_marker("withActivationFactory");
    let mut static_accessors = Vec::new();
    let mut factory_bindings = Vec::new();
    let mut declared: HashSet<String> = HashSet::new();
    if class.has_default_constructor {
        static_accessors.push(format!(
            "static _defaultActivationFactory(fn) {{ return {with_factory}(DynWinRtValue, '{full}', null, fn); }}",
            full = class.full_name,
        ));
        factory_bindings.push(format!(
            "const {} = {}(__get_ActivateInstance, '{}', __activationIid, {}._defaultActivationFactory);",
            factory_binding_name(class, "activate"), lifetime_marker("bindFactoryMethodHandle"), class.full_name, class.name,
        ));
    }
    for (prefix, iface) in class
        .factory_interfaces
        .iter()
        .map(|i| ("f", i))
        .chain(class.static_interfaces.iter().map(|i| ("s", i)))
    {
        let key = format!("{prefix}_{}", iface.name);
        if !iface.iid.is_empty() && declared.insert(key.clone()) {
            static_accessors.push(format!(
                "static {key}(fn) {{ return {with_factory}(DynWinRtValue, '{full}', IID_{iface}, fn); }}",
                iface = iface.name, full = class.full_name
            ));
            if prefix == "s" || !is_composable_factory(class, iface) {
                let bind = lifetime_marker("bindFactoryMethodHandle");
                let method = interface_method_accessor(&format!("_{}", iface.name));
                let binding = factory_binding_name(class, &key);
                // A shared ESM registration may still be in its temporal dead zone.
                factory_bindings.push(format!(
                    "const {binding} = {bind}(slot => {method}(slot), '{full}', IID_{iface}, {class}.{key});",
                    iface = iface.name,
                    full = class.full_name,
                    class = class.name
                ));
            }
        }
    }

    // Required interface inline wrappers
    let mut required_ifaces = Vec::new();
    // Non-method instance members reserve their plain names. Static members live
    // on the constructor and do not collide with flattened instance members.
    // Methods are deduplicated by signature so overloads contributed by required
    // interfaces survive.
    let mut main_member_names: HashSet<String> = members
        .iter()
        .filter_map(|m| match m {
            ProjectedMember::Method(_) => None,
            ProjectedMember::Property(pp) if !pp.is_static => Some(pp.name.clone()),
            ProjectedMember::Event(pe) if !pe.is_static => {
                if !pe.subscribe_name.is_empty() {
                    Some(pe.subscribe_name.clone())
                } else {
                    Some(pe.unsubscribe_name.clone())
                }
            }
            ProjectedMember::Symbol(ps) => Some(symbol_dedup_key(&ps.kind)),
            ProjectedMember::Close { .. } => Some("close".into()),
            ProjectedMember::AsCast => Some("as".into()),
            ProjectedMember::WithByteView(_) => Some("withByteView".into()),
            _ => None,
        })
        .collect();
    let mut main_method_signatures = members
        .iter()
        .filter_map(|member| {
            let ProjectedMember::Method(method) = member else {
                return None;
            };
            Some(method.overload_signature_key())
        })
        .collect::<HashSet<_>>();

    // Track `(member_index, mixin_iface_name, pre_merge_method_name)` for
    // flattened members originating from a shared mixin interface so we can
    // delegate eligible members to `_castProto_<Iface>()` after overload
    // merging while keeping `members` complete for `.d.ts` and `WritableProps`.
    let mut mixin_member_candidates: Vec<(usize, String, Option<String>)> = Vec::new();
    let mut mixin_iface_order: Vec<String> = Vec::new();
    // Track every JS prototype key exported by each candidate shared mixin's
    // `_castProto_<Iface>()` BEFORE flattening skips duplicates, so we never
    // attach a mixin with keys absent from the class's prototype surface and
    // never delegate any key touched by >= 2 mixins (or by an inline member +
    // a mixin), preserving exact JS `class` prototype keys and last-wins
    // descriptor precedence.
    let mut mixin_key_providers: HashMap<String, HashSet<String>> = HashMap::new();
    let mut mixin_exported_keys: HashMap<String, HashSet<String>> = HashMap::new();

    for req_iface in &class.required_interfaces {
        if req_iface.iid.is_empty() {
            continue;
        }
        let is_imported = imported_names.contains(&req_iface.name);
        let is_shared_mixin =
            req_iface.name != class.name && context.is_shared_interface_mixin(req_iface);
        if is_shared_mixin && !mixin_iface_order.contains(&req_iface.name) {
            mixin_iface_order.push(req_iface.name.clone());
        }

        let reg_var = format!("_{}", req_iface.name);
        let iid_const = format!("IID_{}", req_iface.name);
        let temp_target = InvokeTarget::TemporaryCast {
            iid_const: &iid_const,
        };
        let mut ri_members = Vec::new();
        for method in &req_iface.methods {
            if should_skip_raw_collection_method(req_iface, &method.name) {
                continue;
            }
            if let Some(m) = project_instance_method(
                context,
                &reg_var,
                temp_target,
                method,
                known_types,
                &delegate_names,
                Some(req_iface),
                delegate_sigs,
            ) {
                ri_members.push(m);
            }
        }
        project_collection_helpers(
            context,
            req_iface,
            known_types,
            &delegate_names,
            delegate_sigs,
            &mut ri_members,
            &mut imports,
            &mut registrations,
            temp_target,
        );

        // Also build members with this._obj for the standalone interface class
        // (only emitted when we produce an inline wrapper below).
        let mut ri_own_members = Vec::new();
        if !is_imported {
            for method in &req_iface.methods {
                if should_skip_raw_collection_method(req_iface, &method.name) {
                    continue;
                }
                if let Some(m) = project_instance_method(
                    context,
                    &reg_var,
                    InvokeTarget::Borrowed("this._obj"),
                    method,
                    known_types,
                    &delegate_names,
                    Some(req_iface),
                    delegate_sigs,
                ) {
                    ri_own_members.push(m);
                }
            }
            project_collection_helpers(
                context,
                req_iface,
                known_types,
                &delegate_names,
                delegate_sigs,
                &mut ri_own_members,
                &mut imports,
                &mut registrations,
                InvokeTarget::Borrowed("this._obj"),
            );
        }

        // Merge overload names within the required interface members before flatten
        interface_aliases.extend(merge_overload_names(&mut ri_members));

        if is_shared_mixin {
            let exported = mixin_exported_keys
                .entry(req_iface.name.clone())
                .or_default();
            for member in &ri_members {
                let in_cast_proto = match member {
                    ProjectedMember::Property(p) => !p.is_static,
                    ProjectedMember::Method(m) => !m.is_static && !m.js_only,
                    ProjectedMember::Event(e) => !e.is_static,
                    _ => false,
                };
                if in_cast_proto {
                    for key in member_prototype_keys(member) {
                        exported.insert(key.clone());
                        mixin_key_providers
                            .entry(key)
                            .or_default()
                            .insert(req_iface.name.clone());
                    }
                }
            }
        }

        // Flatten: copy members onto the main class.
        // Always flatten, even when the interface is shared/imported — the
        // imported .js file gives users an escape hatch (`new IContentControl(x)...`),
        // but the main class must still expose inherited members directly so that
        // e.g. `button.background = ...` (from Control) reaches the underlying COM
        // vtable instead of silently creating a JS-only field.
        // Allow multiple methods with the same name (overloads).
        for member in &ri_members {
            let name = match member {
                ProjectedMember::Method(pm) => pm.name.clone(),
                ProjectedMember::Property(pp) => pp.name.clone(),
                ProjectedMember::Event(pe) => {
                    if !pe.subscribe_name.is_empty() {
                        pe.subscribe_name.clone()
                    } else {
                        pe.unsubscribe_name.clone()
                    }
                }
                ProjectedMember::Symbol(ps) => symbol_dedup_key(&ps.kind),
                ProjectedMember::Close { .. } => "close".into(),
                ProjectedMember::AsCast => "as".into(),
                ProjectedMember::WithByteView(_) => "withByteView".into(),
                _ => continue,
            };
            if let ProjectedMember::Method(pm) = member {
                if main_member_names.contains(&name) {
                    continue;
                }
                if main_method_signatures.insert(pm.overload_signature_key()) {
                    let idx = members.len();
                    members.push(member.clone());
                    if is_shared_mixin && !pm.is_static && !pm.js_only {
                        mixin_member_candidates.push((
                            idx,
                            req_iface.name.clone(),
                            Some(pm.name.clone()),
                        ));
                    }
                }
            } else if matches!(
                member,
                ProjectedMember::Symbol(ProjectedSymbol {
                    kind: SymbolKind::MapIterator { .. },
                    ..
                })
            ) {
                // Map `[Symbol.iterator]()` yielding `[key, value]` tuples always
                // supersedes `IIterable`'s generic `IKeyValuePair` iterator.
                if let Some(existing) = members.iter_mut().find(|m| {
                    matches!(
                        m,
                        ProjectedMember::Symbol(ProjectedSymbol {
                            kind: SymbolKind::Iterator { .. },
                            ..
                        })
                    )
                }) {
                    *existing = member.clone();
                } else if main_member_names.insert(name) {
                    members.push(member.clone());
                }
            } else if main_member_names.insert(name) {
                let idx = members.len();
                members.push(member.clone());
                if is_shared_mixin {
                    let eligible = match member {
                        ProjectedMember::Property(p) => !p.is_static,
                        ProjectedMember::Event(e) => !e.is_static,
                        _ => false,
                    };
                    if eligible {
                        mixin_member_candidates.push((idx, req_iface.name.clone(), None));
                    }
                }
            }
        }

        // Inline wrapper class inside this file — only when the interface is NOT
        // imported from a shared IContentControl.js. When imported, downstream
        // code uses that standalone file's class instead.
        if !is_imported {
            required_ifaces.push(ProjectedRequiredIface {
                name: req_iface.name.clone(),
                iid: req_iface.iid.clone(),
                disposition: RequiredIfaceDisposition::InlineWrapper,
                members: ri_own_members,
                registration: None,
                has_static_from: true,
                has_parameterized_cast: false,
                is_closable: req_iface.iid == ICLOSABLE_IID,
            });
        }
    }

    // Merge overloaded method names: rename `foo2`, `foo3` to `foo` when `foo` exists.
    // Must happen after flatten so required-interface methods are included.
    interface_aliases.extend(merge_overload_names(&mut members));

    // Append only after every merge, so numeric aliases are not renamed again.
    // Existing public members and their dispatchers must remain unchanged.
    let merged_method_names = members
        .iter()
        .filter_map(|member| match member {
            ProjectedMember::Method(method) => Some(method.name.clone()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let mut alias_signatures = HashSet::new();
    for alias in interface_aliases {
        if !main_member_names.contains(&alias.name)
            && !merged_method_names.contains(&alias.name)
            && alias_signatures.insert(alias.overload_signature_key())
        {
            members.push(ProjectedMember::Method(alias));
        }
    }

    // Decide which flattened required-interface members can be delegated to
    // shared `_castProto_<Iface>()` mixins:
    // 1. A candidate mixin is eligible ONLY if every JS prototype key exported
    //    by `_castProto_<Iface>()` exists on `class Cls`'s actual surviving
    //    prototype surface (`expected_proto_keys`), so `installInterfaceMixin`
    //    can never leak undeclared keys (such as `once*`/`off*` from a
    //    suppressed event) onto `Cls.prototype`.
    // 2. A candidate member of an eligible mixin is delegated ONLY when every
    //    JS prototype key it defines has that single mixin as its sole owner
    //    across `members`, inline `required_ifaces`, and every eligible
    //    mixin's exported prototype keys — preserving exact JS `class`
    //    last-wins descriptor precedence whenever two interfaces share a key.
    let mut expected_proto_keys: HashSet<String> = HashSet::new();
    for member in &members {
        for key in member_prototype_keys(member) {
            expected_proto_keys.insert(key);
        }
    }
    let safe_mixins: HashSet<&str> = mixin_iface_order
        .iter()
        .map(String::as_str)
        .filter(|iface_name| {
            mixin_exported_keys
                .get(*iface_name)
                .is_some_and(|keys| keys.is_subset(&expected_proto_keys))
        })
        .collect();

    let candidate_owner_by_idx: HashMap<usize, (&str, Option<&str>)> = mixin_member_candidates
        .iter()
        .filter(|(_, iface_name, _)| safe_mixins.contains(iface_name.as_str()))
        .map(|(idx, iface_name, pre_name)| (*idx, (iface_name.as_str(), pre_name.as_deref())))
        .collect();
    let mut proto_key_owners: HashMap<String, HashSet<Option<&str>>> = HashMap::new();
    for (idx, member) in members.iter().enumerate() {
        let owner = candidate_owner_by_idx
            .get(&idx)
            .map(|(iface_name, _)| *iface_name);
        for key in member_prototype_keys(member) {
            proto_key_owners.entry(key).or_default().insert(owner);
        }
    }
    for ri in &required_ifaces {
        for member in &ri.members {
            for key in member_prototype_keys(member) {
                proto_key_owners.entry(key).or_default().insert(None);
            }
        }
    }
    for (key, providers) in &mixin_key_providers {
        let entry = proto_key_owners.entry(key.clone()).or_default();
        for iface_name in providers {
            if safe_mixins.contains(iface_name.as_str()) {
                entry.insert(Some(iface_name.as_str()));
            }
        }
    }

    let mut mixin_delegated_members: HashSet<usize> = HashSet::new();
    let mut active_mixins: HashSet<&str> = HashSet::new();
    for (idx, iface_name, pre_name) in &mixin_member_candidates {
        if !safe_mixins.contains(iface_name.as_str()) {
            continue;
        }
        let keys = member_prototype_keys(&members[*idx]);
        let sole_owner = !keys.is_empty()
            && keys.iter().all(|key| {
                proto_key_owners.get(key).is_some_and(|owners| {
                    owners.len() == 1 && owners.contains(&Some(iface_name.as_str()))
                })
            });
        let can_delegate = sole_owner
            && match &members[*idx] {
                ProjectedMember::Property(p) => !p.is_static,
                ProjectedMember::Event(e) => !e.is_static,
                ProjectedMember::Method(m) => {
                    !m.is_static && !m.js_only && pre_name.as_deref() == Some(m.name.as_str())
                }
                _ => false,
            };
        if can_delegate {
            mixin_delegated_members.insert(*idx);
            active_mixins.insert(iface_name.as_str());
        }
    }
    let shared_mixins: Vec<String> = mixin_iface_order
        .into_iter()
        .filter(|name| active_mixins.contains(name.as_str()))
        .collect();

    // Check if _unwrap is used by non-delegated JS members
    let non_delegated_members: Vec<&ProjectedMember> = members
        .iter()
        .enumerate()
        .filter(|(idx, _)| !mixin_delegated_members.contains(idx))
        .map(|(_, member)| member)
        .collect();
    let needs_unwrap = non_delegated_members
        .iter()
        .copied()
        .chain(required_ifaces.iter().flat_map(|ri| ri.members.iter()))
        .any(member_needs_unwrap);
    add_legacy_event_imports(
        &mut imports,
        non_delegated_members
            .iter()
            .copied()
            .chain(required_ifaces.iter().flat_map(|iface| &iface.members)),
    );

    let composable = if has_composable_ctor {
        let mut all_class_member_names: HashSet<String> = members
            .iter()
            .filter_map(|m| match m {
                ProjectedMember::Method(pm) if !pm.is_static => Some(pm.name.clone()),
                ProjectedMember::Property(pp) if !pp.is_static => Some(pp.name.clone()),
                ProjectedMember::Event(pe) if !pe.is_static => {
                    if !pe.subscribe_name.is_empty() {
                        Some(pe.subscribe_name.clone())
                    } else {
                        Some(pe.unsubscribe_name.clone())
                    }
                }
                ProjectedMember::Symbol(ps) => Some(symbol_dedup_key(&ps.kind)),
                ProjectedMember::Close { .. } => Some("close".into()),
                ProjectedMember::AsCast => Some("as".into()),
                ProjectedMember::WithByteView(_) => Some("withByteView".into()),
                _ => None,
            })
            .collect();
        let existing_member_names = all_class_member_names.clone();
        let mut override_name_interfaces: HashMap<String, HashSet<String>> = HashMap::new();
        for (iface_idx, iface) in class.overridable_interfaces.iter().enumerate() {
            let iface_key = if !iface.iid.is_empty() {
                iface.iid.to_ascii_lowercase()
            } else {
                format!("#{iface_idx}:{}", iface.name)
            };
            for method in &iface.methods {
                let name = super::implementation::overridable_method_name(method);
                override_name_interfaces
                    .entry(name)
                    .or_default()
                    .insert(iface_key.clone());
            }
        }
        let ambiguous_override_names: HashSet<String> = override_name_interfaces
            .into_iter()
            .filter(|(_, ifaces)| ifaces.len() > 1)
            .map(|(name, _)| name)
            .collect();

        let mut all_override_names: Vec<String> = class
            .overridable_interfaces
            .iter()
            .flat_map(|iface| iface.methods.iter())
            .map(super::implementation::overridable_method_name)
            .collect();
        all_override_names.sort();
        all_override_names.dedup();

        let mut base_slot_tables = Vec::new();
        let mut support_code = String::new();
        let mut declarations = String::new();
        let mut spec_exprs = Vec::new();
        let mut base_methods = Vec::new();
        let mut emitted_base_slots: HashSet<(String, usize)> = HashSet::new();
        let mut override_uses_structs = false;
        let mut override_uses_arrays = false;

        for iface in &class.overridable_interfaces {
            let iid_var = format!("IID_{}", iface.name);
            if let Ok(proj) = super::implementation::project_overridable_interface(
                context,
                iface,
                known_types,
                &all_delegate_names,
                &iid_var,
                &ambiguous_override_names,
                &existing_member_names,
            ) {
                if !proj.base_slot_table.is_empty() {
                    base_slot_tables.push(proj.base_slot_table);
                }
                if !proj.support_code.is_empty() {
                    support_code.push_str(&proj.support_code);
                    support_code.push('\n');
                }
                if !proj.declarations.is_empty() {
                    declarations.push_str(&proj.declarations);
                }
                spec_exprs.push(proj.spec_expr);
                override_uses_structs |= proj.uses_structs;
                override_uses_arrays |= proj.uses_arrays;
                for method in proj.methods {
                    let slot_key = (
                        method.interface_iid.to_ascii_lowercase(),
                        method.vtable_index,
                    );
                    if emitted_base_slots.insert(slot_key)
                        && all_class_member_names.insert(method.name.clone())
                    {
                        base_methods.push(method);
                    }
                }
            }
        }

        for symbol in [
            Some("DynWinRtInterfacePlan"),
            override_uses_structs.then_some("DynWinRtStruct"),
            override_uses_arrays.then_some("DynWinRtArray"),
        ]
        .into_iter()
        .flatten()
        {
            if !imports[0].symbols.iter().any(|existing| existing == symbol) {
                imports[0].symbols.push(symbol.into());
            }
        }

        let all_override_list = all_override_names
            .iter()
            .map(|n| serde_json::to_string(n).expect("string serialization"))
            .collect::<Vec<_>>()
            .join(", ");
        let override_tables = if spec_exprs.is_empty() {
            format!(
                "const __allOverrides_{cls} = [{all_override_list}];\nconst __overrideSpecs_{cls} = [];\n",
                cls = class.name,
            )
        } else {
            format!(
                "const __allOverrides_{cls} = [{all_override_list}];\nconst __overrideSpecs_{cls} = [\n    {},\n];\n",
                spec_exprs.join(",\n    "),
                cls = class.name,
            )
        };
        let emit_dispose_method = !is_closable && !all_class_member_names.contains("dispose");
        Some(ProjectedComposableSupport {
            base_slot_tables,
            support_code,
            declarations,
            override_tables,
            base_methods,
            emit_dispose_method,
        })
    } else {
        None
    };

    let runtime_class_registration = (context.runtime_classes_mode()
        == super::JavaScriptRuntimeClassesMode::OnDemand
        && class
            .default_interface
            .as_ref()
            .is_some_and(|di| !di.iid.is_empty()))
    .then(|| ProjectedRuntimeClassRegistration {
        full_name: class.full_name.clone(),
        ancestor_classes: class
            .ancestor_classes
            .iter()
            .map(|ancestor| format!("{}.{}", ancestor.namespace, ancestor.name))
            .collect(),
    });

    let doc = build_doc_info(class.doc.as_deref(), class.deprecated.as_deref(), None, &[]);
    let writable_props =
        context
            .writable_props_helper_name(class)
            .map(|name| ProjectedWritableProps {
                name,
                extends: None,
                omit_from_extends: Vec::new(),
                props: extract_writable_props(&members),
            });

    let mut file = ProjectedFile {
        name: class.name.clone(),
        flags_helper: context.flags_helper.clone(),
        imports,
        iid_consts,
        registrations,
        structs,
        classes: vec![ProjectedClass {
            name: class.name.clone(),
            doc,
            members,
            required_ifaces,
            static_accessors,
            factory_bindings,
            is_closable,
            composable,
            runtime_class_registration,
            writable_props,
            shared_mixins,
            mixin_delegated_members,
        }],
        enums: vec![],
        ifaces: vec![],
        delegates: vec![],
        needs_unwrap_helper: needs_unwrap,
        needs_activation_factory: class.has_default_constructor,
    };
    finalize_projected_file_shared_imports(&mut file);
    file
}

fn finalize_projected_file_shared_imports(file: &mut ProjectedFile) {
    fn collect_ident_accessors(text: &str, accessors: &mut HashSet<String>) {
        let bytes = text.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        while i < len {
            let b = bytes[i];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
                let start = i;
                i += 1;
                while i < len {
                    let c = bytes[i];
                    if c < 0x80 {
                        if c.is_ascii_alphanumeric() || c == b'_' || c == b'$' {
                            i += 1;
                        } else {
                            break;
                        }
                    } else if let Some(ch) = text[i..].chars().next()
                        && ch.is_alphanumeric()
                    {
                        i += ch.len_utf8();
                    } else {
                        break;
                    }
                }
                let tok = &text[start..i];
                if (tok.starts_with("_m") && tok.len() > 2) || tok.starts_with("_getIter_") {
                    accessors.insert(tok.to_string());
                }
            } else if b >= 0x80 {
                if let Some(ch) = text[i..].chars().next() {
                    i += ch.len_utf8();
                } else {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
    }

    fn collect_enum_markers(text: &str, enums: &mut BTreeSet<String>) {
        let enum_prefix = format!("{REF_MARKER_PREFIX}_enumType_");
        let mut cursor = 0usize;
        while let Some(rel) = text[cursor..].find(&enum_prefix) {
            let start = cursor + rel + enum_prefix.len();
            let rest = &text[start..];
            let Some(end) = rest.find(REF_MARKER_SUFFIX) else {
                break;
            };
            let name = &rest[..end];
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
            {
                enums.insert(name.to_string());
                cursor = start + end + REF_MARKER_SUFFIX.len();
            } else {
                cursor = start;
            }
        }
    }

    fn scan_text(text: &str, accessors: &mut HashSet<String>, enums: &mut BTreeSet<String>) {
        collect_ident_accessors(text, accessors);
        collect_enum_markers(text, enums);
    }

    fn visit_member(
        member: &ProjectedMember,
        accessors: &mut HashSet<String>,
        enums: &mut BTreeSet<String>,
    ) {
        match member {
            ProjectedMember::Constructor(ctor) => {
                for line in &ctor.body_lines {
                    scan_text(line, accessors, enums);
                }
            }
            ProjectedMember::FromNative { obj_expr, .. } => scan_text(obj_expr, accessors, enums),
            ProjectedMember::Property(prop) => {
                scan_text(&prop.getter_expr, accessors, enums);
                if let Some(ref setter) = prop.setter_line {
                    scan_text(setter, accessors, enums);
                }
            }
            ProjectedMember::Method(method) => {
                scan_text(&method.invoke_expr, accessors, enums);
                if let Some(ref s) = method.sync_return_expr {
                    scan_text(s, accessors, enums);
                }
                if let Some(ref s) = method.async_convert_v {
                    scan_text(s, accessors, enums);
                }
                if let Some(ref s) = method.progress_convert {
                    scan_text(s, accessors, enums);
                }
                if let Some(ref s) = method.array_return_expr {
                    scan_text(s, accessors, enums);
                }
            }
            ProjectedMember::Event(event) => {
                if !event.subscribe_name.is_empty() && event.delegate_create.is_some() {
                    accessors.insert(interface_method_accessor(&event.add_iface_var));
                }
                if event.remove_vtable_index.is_some()
                    || (event.subscribe_name.is_empty() && !event.unsubscribe_name.is_empty())
                {
                    accessors.insert(interface_method_accessor(&event.remove_iface_var));
                }
                if let Some(ref create) = event.delegate_create {
                    scan_text(create, accessors, enums);
                }
                if let Some(ref legacy) = event.legacy_callback {
                    scan_text(&legacy.callback, accessors, enums);
                    if let Some(ref guard) = legacy.runtime_guard {
                        scan_text(guard, accessors, enums);
                    }
                }
                scan_text(&event.add_obj_expr, accessors, enums);
                scan_text(&event.remove_obj_expr, accessors, enums);
            }
            ProjectedMember::Symbol(sym) => match &sym.kind {
                SymbolKind::Iterator { body_lines, .. } => {
                    for line in body_lines {
                        scan_text(line, accessors, enums);
                    }
                }
                SymbolKind::MapEntries {
                    iter_helper,
                    key_convert,
                    value_convert,
                    ..
                } => {
                    scan_text(iter_helper, accessors, enums);
                    scan_text(key_convert, accessors, enums);
                    scan_text(value_convert, accessors, enums);
                }
                SymbolKind::MapKeys {
                    iter_helper,
                    key_convert,
                    ..
                } => {
                    scan_text(iter_helper, accessors, enums);
                    scan_text(key_convert, accessors, enums);
                }
                SymbolKind::MapValues {
                    iter_helper,
                    value_convert,
                    ..
                } => {
                    scan_text(iter_helper, accessors, enums);
                    scan_text(value_convert, accessors, enums);
                }
                _ => {}
            },
            ProjectedMember::AsCast
            | ProjectedMember::Close { .. }
            | ProjectedMember::WithByteView(_) => {}
        }
    }

    // 1. Collect all referenced `_m*`/`_getIter_*` accessors and `_enumType_*` markers from the file body.
    let mut referenced_accessors: HashSet<String> = HashSet::new();
    let mut referenced_enums: BTreeSet<String> = BTreeSet::new();

    for iid in &file.iid_consts {
        scan_text(
            &iid.rhs_expr,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
    }
    for s in &file.structs {
        scan_text(
            &s.type_expr,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
        for line in &s.pack_body {
            scan_text(line, &mut referenced_accessors, &mut referenced_enums);
        }
        for line in &s.unpack_body {
            scan_text(line, &mut referenced_accessors, &mut referenced_enums);
        }
    }
    for class in &file.classes {
        for accessor in class.static_accessors.iter().chain(&class.factory_bindings) {
            scan_text(accessor, &mut referenced_accessors, &mut referenced_enums);
        }
        for (idx, member) in class.members.iter().enumerate() {
            if class.mixin_delegated_members.contains(&idx) {
                continue;
            }
            visit_member(member, &mut referenced_accessors, &mut referenced_enums);
        }
        for ri in &class.required_ifaces {
            for member in &ri.members {
                visit_member(member, &mut referenced_accessors, &mut referenced_enums);
            }
        }
        if let Some(ref comp) = class.composable {
            for table in &comp.base_slot_tables {
                scan_text(table, &mut referenced_accessors, &mut referenced_enums);
            }
            scan_text(
                &comp.support_code,
                &mut referenced_accessors,
                &mut referenced_enums,
            );
            scan_text(
                &comp.override_tables,
                &mut referenced_accessors,
                &mut referenced_enums,
            );
            for method in &comp.base_methods {
                scan_text(
                    &method.js_body,
                    &mut referenced_accessors,
                    &mut referenced_enums,
                );
            }
        }
    }
    for iface in &file.ifaces {
        if let Some(ref direct) = iface.direct_closable_dispose {
            referenced_accessors.insert(interface_method_accessor(&direct.reg_var));
        }
        scan_text(
            &iface.implementation.support_code,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
        scan_text(
            &iface.implementation.factory_body,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
        for member in &iface.members {
            visit_member(member, &mut referenced_accessors, &mut referenced_enums);
        }
        for member in &iface.shared_mixin_members {
            visit_member(member, &mut referenced_accessors, &mut referenced_enums);
        }
    }
    for delegate in &file.delegates {
        scan_text(
            &delegate.iid_rhs,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
        scan_text(
            &delegate.param_types_expr,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
        scan_text(
            &delegate.projection.support_code,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
        scan_text(
            &delegate.projection.factory_body,
            &mut referenced_accessors,
            &mut referenced_enums,
        );
    }

    // 2. Prune unreferenced non-exported registrations (e.g. IStringable when
    //    `toString()` delegates through `IStringable.from(this._obj)`).
    file.registrations
        .retain(|reg| reg.exported || referenced_accessors.contains(&reg.accessor_name));

    // 3. Emit runtime-only imports for retained shared registrations, and scan
    //    retained inline registrations for shared enum type markers.
    let mut shared_reg_imports: Vec<(String, String)> = Vec::new();
    for reg in &file.registrations {
        if let Some(ref module_name) = reg.shared_from_module {
            shared_reg_imports.push((module_name.clone(), reg.accessor_name.clone()));
        } else {
            collect_enum_markers(&reg.inline_code, &mut referenced_enums);
        }
    }
    shared_reg_imports.sort();
    shared_reg_imports.dedup();
    for (module_name, accessor) in shared_reg_imports {
        file.imports.push(ProjectedImport {
            symbols: vec![accessor],
            from: format!("./{module_name}.js"),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
    }

    // 3b. Emit deterministic runtime-only imports for shared prototype mixins.
    let mut mixin_imports: BTreeSet<String> = BTreeSet::new();
    for class in &file.classes {
        for mixin_iface in &class.shared_mixins {
            if mixin_iface != &file.name {
                mixin_imports.insert(mixin_iface.clone());
            }
        }
    }
    for mixin_iface in mixin_imports {
        file.imports.push(ProjectedImport {
            symbols: vec![interface_mixin_export_name(&mixin_iface)],
            from: format!("./{mixin_iface}.js"),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
    }

    // 4. Emit deterministic runtime-only imports for all referenced shared enums.
    for enum_name in referenced_enums {
        if enum_name == file.name {
            continue;
        }
        file.imports.push(ProjectedImport {
            symbols: vec![enum_type_export_name(&enum_name)],
            from: format!("./{enum_name}.js"),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
    }
}

fn extract_writable_props(members: &[ProjectedMember]) -> Vec<ProjectedWritableProp> {
    let mut seen = HashSet::new();
    members
        .iter()
        .filter_map(|member| {
            let ProjectedMember::Property(prop) = member else {
                return None;
            };
            if prop.is_static || prop.setter_line.is_none() || !seen.insert(prop.name.clone()) {
                return None;
            }
            let ts_type = prop
                .setter_ts_type
                .as_ref()
                .unwrap_or(&prop.ts_type)
                .clone();
            let doc = prop.doc.as_ref().and_then(|d| {
                (d.summary.is_some() || d.deprecated.is_some()).then(|| DocInfo {
                    summary: d.summary.clone(),
                    deprecated: d.deprecated.clone(),
                    returns: None,
                    params: vec![],
                })
            });
            Some(ProjectedWritableProp {
                name: prop.name.clone(),
                ts_type,
                doc,
            })
        })
        .collect()
}

/// Link `ProjectedWritableProps` across a batch of projected runtime classes so
/// derived classes extend their nearest generated ancestor's `*WritableProps`
/// interface instead of duplicating inherited writable properties.
///
/// Only ancestors present in the same batch are extended, guaranteeing identical
/// `known_types` and setter type projections so `extends` never triggers TS2430.
/// Any base property shadowed on a derived class with a different setter type or
/// hidden by a readonly/non-property member is omitted via `Omit<Base, ...>`.
pub fn link_writable_props_inheritance(
    context: &JavaScriptProjectionContext,
    classes: &[&ClassMeta],
    files: &mut [ProjectedFile],
) {
    debug_assert_eq!(classes.len(), files.len());
    let mut by_projected_name: HashMap<
        String,
        (String, std::collections::BTreeMap<String, String>),
    > = HashMap::with_capacity(files.len());
    for file in files.iter() {
        let Some(class) = file.classes.first() else {
            continue;
        };
        let Some(ref wp) = class.writable_props else {
            continue;
        };
        let prop_map = wp
            .props
            .iter()
            .map(|p| (p.name.clone(), p.ts_type.clone()))
            .collect();
        by_projected_name.insert(class.name.clone(), (wp.name.clone(), prop_map));
    }

    for (meta, file) in classes.iter().zip(files.iter_mut()) {
        let Some(class) = file.classes.first_mut() else {
            continue;
        };
        let Some(ref mut wp) = class.writable_props else {
            continue;
        };
        let resolved_ancestor = if !meta.ancestor_classes.is_empty() {
            meta.ancestor_classes.iter().find_map(|ancestor| {
                let projected = context.projected_name(
                    &ancestor.namespace,
                    &ancestor.name,
                    super::JavaScriptTypeKind::Class,
                );
                (projected != class.name && by_projected_name.contains_key(&projected))
                    .then_some(projected)
            })
        } else {
            meta.base_class.as_ref().and_then(|base| {
                if base.name != class.name && by_projected_name.contains_key(&base.name) {
                    Some(base.name.clone())
                } else {
                    let projected = context.projected_name(
                        &base.namespace,
                        &base.name,
                        super::JavaScriptTypeKind::Class,
                    );
                    (projected != class.name && by_projected_name.contains_key(&projected))
                        .then_some(projected)
                }
            })
        };
        let Some(ancestor_proj) = resolved_ancestor else {
            continue;
        };
        let (base_wp_name, base_props) = &by_projected_name[&ancestor_proj];
        let own_prop_map: HashMap<&str, &str> = wp
            .props
            .iter()
            .map(|p| (p.name.as_str(), p.ts_type.as_str()))
            .collect();
        let mut omit_from_extends = Vec::new();
        for (base_prop, base_type) in base_props {
            if own_prop_map.get(base_prop.as_str()).copied() != Some(base_type.as_str()) {
                omit_from_extends.push(base_prop.clone());
            }
        }
        wp.props.retain(|prop| {
            base_props.get(&prop.name).map(String::as_str) != Some(prop.ts_type.as_str())
        });
        wp.extends = Some(base_wp_name.clone());
        wp.omit_from_extends = omit_from_extends;
        file.imports.push(ProjectedImport {
            symbols: vec![base_wp_name.clone()],
            from: format!("./{}.js", ancestor_proj),
            runtime_only: false,
            dts_only: true,
            is_runtime_package: false,
        });
    }
}

/// Project a single interface into a ProjectedFile.
pub fn project_interface(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_sig_refs: &HashMap<String, Vec<String>>,
) -> ProjectedFile {
    let empty = HashMap::new();
    project_interface_with_required(
        context,
        iface,
        known_types,
        delegate_type_names,
        delegate_sigs,
        delegate_sig_refs,
        &empty,
    )
}

/// Project a single interface into a ProjectedFile, flattening any resolved
/// transitive required interfaces (such as `IMap<String, Object>` and
/// `IObservableMap<String, Object>` on `IPropertySet`) via temporary QI casts.
pub fn project_interface_with_required(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_sig_refs: &HashMap<String, Vec<String>>,
    interface_lookup: &HashMap<crate::types::TypeIdentity, &InterfaceMeta>,
) -> ProjectedFile {
    // Check if delegate
    let is_delegate = iface.methods.iter().any(|m| m.name == ".ctor")
        && iface.methods.iter().any(|m| m.name == "Invoke");
    if is_delegate {
        let scoped = context.with_flags_scope(&iface.name, &[iface], known_types);
        return project_delegate_with_names(
            &scoped,
            iface,
            known_types,
            delegate_type_names,
            delegate_sigs,
            delegate_sig_refs,
        );
    }

    let mut seen_req_names: HashSet<String> = HashSet::from([iface.name.clone()]);
    let mut required_ifaces: Vec<&InterfaceMeta> = Vec::new();
    let mut synthetic_required: Vec<TypeMeta> = Vec::new();
    if iface.generic_piid.as_deref() == Some(PIID_IOBSERVABLE_VECTOR)
        && iface.generic_args.len() == 1
    {
        synthetic_required.push(TypeMeta::Parameterized {
            namespace: crate::meta::WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
            name: "IVector".into(),
            piid: PIID_IVECTOR.into(),
            args: iface.generic_args.clone(),
        });
    } else if iface.generic_piid.as_deref() == Some(PIID_IOBSERVABLE_MAP)
        && iface.generic_args.len() == 2
    {
        synthetic_required.push(TypeMeta::Parameterized {
            namespace: crate::meta::WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE.into(),
            name: "IMap".into(),
            piid: PIID_IMAP.into(),
            args: iface.generic_args.clone(),
        });
    }
    for req_type in iface
        .implementation_metadata
        .required_interfaces
        .iter()
        .chain(synthetic_required.iter())
    {
        if let Some(req_iface) = interface_lookup.get(&req_type.type_identity()) {
            if !req_iface.is_delegate()
                && (!req_iface.iid.is_empty() || req_iface.generic_piid.is_some())
                && seen_req_names.insert(req_iface.name.clone())
            {
                required_ifaces.push(req_iface);
            }
        }
    }

    let mut scope_ifaces: Vec<&InterfaceMeta> = Vec::with_capacity(1 + required_ifaces.len());
    scope_ifaces.push(iface);
    scope_ifaces.extend(required_ifaces.iter().copied());
    let scoped = context.with_flags_scope(&iface.name, &scope_ifaces, known_types);
    let context = &scoped;

    let mut used_structs = collect_used_structs_from_iface(iface);
    let mut seen_struct_names: HashSet<String> = used_structs
        .iter()
        .filter_map(|s| match s {
            TypeMeta::Struct { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    for arg in &iface.generic_args {
        let mut arg_seen = HashSet::new();
        let mut arg_structs = Vec::new();
        crate::codegen::winrt::shared::structs::collect_used_structs_from_type(
            arg,
            &mut arg_seen,
            &mut arg_structs,
        );
        for s in arg_structs {
            if let TypeMeta::Struct { ref name, .. } = s
                && seen_struct_names.insert(name.clone())
            {
                used_structs.push(s);
            }
        }
    }
    for req_iface in &required_ifaces {
        for s in collect_used_structs_from_iface(req_iface) {
            if let TypeMeta::Struct { ref name, .. } = s
                && seen_struct_names.insert(name.clone())
            {
                used_structs.push(s);
            }
        }
    }
    let has_structs = !used_structs.is_empty();

    let mut delegate_names: HashSet<String> = HashSet::new();
    let mut runtime_delegate_names: HashSet<String> = HashSet::new();
    let mut output_delegate_names: HashSet<String> = HashSet::new();
    let mut container_input_delegate_names: HashSet<String> = HashSet::new();
    for target_iface in std::iter::once(iface).chain(required_ifaces.iter().copied()) {
        collect_known_delegate_names_from_methods(
            context,
            &target_iface.methods,
            delegate_type_names,
            &mut delegate_names,
        );
        collect_runtime_delegate_names_from_methods(
            context,
            &target_iface.methods,
            delegate_type_names,
            delegate_sigs,
            &mut runtime_delegate_names,
        );
        collect_output_delegate_names_from_methods(
            context,
            &target_iface.methods,
            delegate_type_names,
            delegate_sigs,
            &mut output_delegate_names,
        );
        collect_container_input_delegate_names_from_methods(
            context,
            &target_iface.methods,
            delegate_type_names,
            delegate_sigs,
            &mut container_input_delegate_names,
        );
        for arg in &target_iface.generic_args {
            collect_known_delegate_names_from_type(
                context,
                arg,
                delegate_type_names,
                &mut delegate_names,
            );
            collect_output_delegate_names_from_type(
                context,
                arg,
                delegate_type_names,
                delegate_sigs,
                &mut output_delegate_names,
            );
        }
    }

    // Build imports
    let mut imports = Vec::new();
    imports.push(build_runtime_import(context, has_structs));
    imports.push(build_runtime_dts_import(context));

    let mut seen_collection_imports: HashSet<String> = HashSet::new();
    for target_iface in std::iter::once(iface).chain(required_ifaces.iter().copied()) {
        for cname in interface_generics(context, target_iface) {
            if cname != iface.name
                && !delegate_names.contains(&cname)
                && seen_collection_imports.insert(cname.clone())
            {
                imports.push(ProjectedImport {
                    symbols: vec![cname.clone()],
                    from: format!("./{}.js", cname),
                    runtime_only: false,
                    dts_only: false,
                    is_runtime_package: false,
                });
            }
        }
    }

    let mut sorted_delegates: Vec<_> = runtime_delegate_names.iter().collect();
    sorted_delegates.sort();
    for dname in &sorted_delegates {
        imports.push(ProjectedImport {
            symbols: vec![context.delegate_helper_name(dname, "delegate-create", "Create")],
            from: format!("./{}.js", dname),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
        let callable = context.delegate_helper_name(dname, "delegate-callable", "Callable");
        imports.push(ProjectedImport {
            symbols: vec![dname.to_string(), callable],
            from: format!("./{}.js", dname),
            runtime_only: false,
            dts_only: true,
            is_runtime_package: false,
        });
    }
    let mut sorted_output_delegates: Vec<_> = output_delegate_names.iter().collect();
    sorted_output_delegates.sort();
    for dname in &sorted_output_delegates {
        imports.push(ProjectedImport {
            symbols: vec![context.delegate_helper_name(dname, "delegate-wrap", "FromValue")],
            from: format!("./{}.js", dname),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
        let callable = context.delegate_helper_name(dname, "delegate-callable", "Callable");
        imports.push(ProjectedImport {
            symbols: vec![callable],
            from: format!("./{}.js", dname),
            runtime_only: false,
            dts_only: true,
            is_runtime_package: false,
        });
    }
    let mut sorted_container_input_delegates: Vec<_> = container_input_delegate_names
        .iter()
        .filter(|dname| {
            *dname != &iface.name
                && !runtime_delegate_names.contains(*dname)
                && !output_delegate_names.contains(*dname)
        })
        .collect();
    sorted_container_input_delegates.sort();
    for dname in sorted_container_input_delegates {
        let callable = context.delegate_helper_name(dname, "delegate-callable", "Callable");
        imports.push(ProjectedImport {
            symbols: vec![callable],
            from: format!("./{}.js", dname),
            runtime_only: false,
            dts_only: true,
            is_runtime_package: false,
        });
    }

    let mut type_imports = collect_iface_type_imports(iface);
    for req_iface in &required_ifaces {
        type_imports.extend(
            crate::codegen::winrt::shared::imports::collect_iface_type_imports_except(
                req_iface,
                &iface.name,
            ),
        );
    }
    let mut sorted_type_imports: Vec<_> = type_imports.iter().collect();
    sorted_type_imports
        .sort_by(|a, b| (&a.namespace, &a.name, &a.kind).cmp(&(&b.namespace, &b.name, &b.kind)));
    let mut imported_names: HashSet<String> = HashSet::new();
    let mut imported_iids: HashSet<String> = HashSet::new();
    for r in &sorted_type_imports {
        if known_types.contains(&r.name)
            && !delegate_names.contains(&r.name)
            && r.name != iface.name
            && !imported_names.contains(&r.name)
        {
            imports.push(format_type_import_projected(&r.name, r.kind));
            imported_names.insert(r.name.clone());
            if r.kind == TypeKind::Interface {
                imported_iids.insert(format!("IID_{}", r.name));
            }
        }
    }

    // Import types referenced in delegate callback signatures
    for dname in &sorted_delegates {
        if let Some(ref_types) = delegate_sig_refs.get(*dname) {
            for rt in ref_types {
                if !imported_names.contains(rt) && !delegate_names.contains(rt) && rt != &iface.name
                {
                    imports.push(format_type_import_projected(rt, TypeKind::Class));
                    imported_names.insert(rt.clone());
                }
            }
        }
    }

    // IID const
    let mut iid_consts = Vec::new();
    if let Some(rhs) = interface_iid_rhs(context, iface) {
        let ty = infer_const_type(&format!("IID_{}", iface.name), &rhs);
        iid_consts.push(ProjectedIidConst {
            name: format!("IID_{}", iface.name),
            rhs_expr: rhs,
            ts_type: ty,
            exported: true,
        });
    }
    let mut declared_iids = iid_consts
        .iter()
        .map(|constant| constant.name.clone())
        .collect::<HashSet<_>>();
    for req_iface in &required_ifaces {
        let iid_name = format!("IID_{}", req_iface.name);
        if !imported_iids.contains(&iid_name)
            && declared_iids.insert(iid_name.clone())
            && let Some(rhs) = interface_iid_rhs(context, req_iface)
        {
            let ty = infer_const_type(&iid_name, &rhs);
            iid_consts.push(ProjectedIidConst {
                name: iid_name,
                rhs_expr: rhs,
                ts_type: ty,
                exported: false,
            });
        }
    }
    let mut argument_iids = Vec::new();
    for target_iface in std::iter::once(iface).chain(required_ifaces.iter().copied()) {
        for method in &target_iface.methods {
            for parameter in &method.params {
                if parameter.direction == ParamDirection::In {
                    collect_runtime_class_iid_consts(context, &parameter.typ, &mut argument_iids);
                }
            }
        }
    }
    argument_iids.sort();
    argument_iids.dedup();
    for (name, iid_expr) in argument_iids {
        if declared_iids.insert(name.clone()) {
            iid_consts.push(ProjectedIidConst {
                name,
                rhs_expr: iid_expr,
                ts_type: "WinGuid".into(),
                exported: false,
            });
        }
    }

    // Registration (deduplicated by registration var name, matching project_class)
    let mut emitted_reg_vars: HashSet<String> = HashSet::new();
    let mut registrations = Vec::new();
    for target_iface in std::iter::once(iface).chain(required_ifaces.iter().copied()) {
        let var_name = format!("_{}", target_iface.name);
        if emitted_reg_vars.insert(var_name.clone()) {
            let is_primary = std::ptr::eq(target_iface, iface);
            if !is_primary
                && target_iface.name != iface.name
                && context.can_reuse_shared_interface_registration(target_iface)
            {
                registrations.push(shared_interface_registration(&target_iface.name));
            } else {
                registrations.push(generate_interface_registration(
                    context,
                    target_iface,
                    &var_name,
                    is_primary,
                ));
            }
        }
    }

    // Struct helpers
    let structs = project_structs_or_imports(
        context,
        &iface.name,
        &used_structs,
        known_types,
        &mut imports,
    );

    // Members
    let iface_var = format!("_{}", iface.name);
    let mut members = Vec::new();
    for method in &iface.methods {
        if should_skip_raw_collection_method(iface, &method.name) {
            continue;
        }
        if let Some(m) = project_instance_method(
            context,
            &iface_var,
            InvokeTarget::Borrowed("this._obj"),
            method,
            known_types,
            &delegate_names,
            Some(iface),
            delegate_sigs,
        ) {
            members.push(m);
        }
    }

    // Collection helpers
    project_collection_helpers(
        context,
        iface,
        known_types,
        &delegate_names,
        delegate_sigs,
        &mut members,
        &mut imports,
        &mut registrations,
        InvokeTarget::Borrowed("this._obj"),
    );

    let iface_has_own_close = members.iter().any(|m| match m {
        ProjectedMember::Method(pm) => !pm.is_static && pm.name == "close",
        ProjectedMember::Property(pp) => !pp.is_static && pp.name == "close",
        ProjectedMember::Event(pe) => {
            !pe.is_static && (pe.subscribe_name == "close" || pe.unsubscribe_name == "close")
        }
        ProjectedMember::Close { .. } => true,
        _ => false,
    });
    let mut closable_close_flattened = false;

    // Flatten transitive required interfaces (e.g. IMap/IObservableMap on IPropertySet)
    // using the same TemporaryCast + MapIterator-over-Iterator deduplication as classes.
    if !required_ifaces.is_empty() {
        let mut main_member_names: HashSet<String> = members
            .iter()
            .filter_map(|m| match m {
                ProjectedMember::Property(pp) if !pp.is_static => Some(pp.name.clone()),
                ProjectedMember::Event(pe) if !pe.is_static => {
                    Some(if !pe.subscribe_name.is_empty() {
                        pe.subscribe_name.clone()
                    } else {
                        pe.unsubscribe_name.clone()
                    })
                }
                ProjectedMember::Symbol(ps) => Some(symbol_dedup_key(&ps.kind)),
                ProjectedMember::Close { .. } => Some("close".into()),
                ProjectedMember::AsCast => Some("as".into()),
                ProjectedMember::WithByteView(_) => Some("withByteView".into()),
                _ => None,
            })
            .collect();
        let mut main_method_signatures: HashSet<String> = members
            .iter()
            .filter_map(|m| match m {
                ProjectedMember::Method(pm) => Some(pm.overload_signature_key()),
                _ => None,
            })
            .collect();

        for req_iface in &required_ifaces {
            let is_req_closable = req_iface.iid.eq_ignore_ascii_case(ICLOSABLE_IID);
            let reg_var = format!("_{}", req_iface.name);
            let iid_const = format!("IID_{}", req_iface.name);
            let temp_target = InvokeTarget::TemporaryCast {
                iid_const: &iid_const,
            };
            let mut ri_members = Vec::new();
            for method in &req_iface.methods {
                if should_skip_raw_collection_method(req_iface, &method.name) {
                    continue;
                }
                if let Some(m) = project_instance_method(
                    context,
                    &reg_var,
                    temp_target,
                    method,
                    known_types,
                    &delegate_names,
                    Some(req_iface),
                    delegate_sigs,
                ) {
                    ri_members.push(m);
                }
            }
            project_collection_helpers(
                context,
                req_iface,
                known_types,
                &delegate_names,
                delegate_sigs,
                &mut ri_members,
                &mut imports,
                &mut registrations,
                temp_target,
            );

            for member in ri_members {
                let name = match &member {
                    ProjectedMember::Method(pm) => pm.name.clone(),
                    ProjectedMember::Property(pp) => pp.name.clone(),
                    ProjectedMember::Event(pe) => {
                        if !pe.subscribe_name.is_empty() {
                            pe.subscribe_name.clone()
                        } else {
                            pe.unsubscribe_name.clone()
                        }
                    }
                    ProjectedMember::Symbol(ps) => symbol_dedup_key(&ps.kind),
                    ProjectedMember::Close { .. } => "close".into(),
                    ProjectedMember::AsCast => "as".into(),
                    ProjectedMember::WithByteView(_) => "withByteView".into(),
                    _ => continue,
                };
                if let ProjectedMember::Method(pm) = &member {
                    if main_member_names.contains(&name) {
                        continue;
                    }
                    if main_method_signatures.insert(pm.overload_signature_key()) {
                        if is_req_closable && pm.name == "close" && pm.params.is_empty() {
                            closable_close_flattened = true;
                        }
                        members.push(member);
                    }
                } else if matches!(
                    &member,
                    ProjectedMember::Symbol(ProjectedSymbol {
                        kind: SymbolKind::MapIterator { .. },
                        ..
                    })
                ) {
                    if let Some(existing) = members.iter_mut().find(|m| {
                        matches!(
                            m,
                            ProjectedMember::Symbol(ProjectedSymbol {
                                kind: SymbolKind::Iterator { .. },
                                ..
                            })
                        )
                    }) {
                        *existing = member;
                    } else if main_member_names.insert(name) {
                        members.push(member);
                    }
                } else if matches!(
                    &member,
                    ProjectedMember::Symbol(ProjectedSymbol {
                        kind: SymbolKind::Iterator { body_lines, .. },
                        ..
                    }) if !body_lines.is_empty()
                ) {
                    // IVector/IVectorView's generator iterator supersedes IIterable's `first()` iterator.
                    if let Some(existing) = members.iter_mut().find(|m| {
                        matches!(
                            m,
                            ProjectedMember::Symbol(ProjectedSymbol {
                                kind: SymbolKind::Iterator { body_lines, .. },
                                ..
                            }) if body_lines.is_empty()
                        )
                    }) {
                        *existing = member;
                    } else if main_member_names.insert(name) {
                        members.push(member);
                    }
                } else if main_member_names.insert(name) {
                    members.push(member);
                }
            }
        }
    }

    // Static create() / companion cast helpers for IVector / IMap / IObservableVector / IObservableMap
    let has_flattened_vector = required_ifaces
        .iter()
        .any(|ri| ri.generic_piid.as_deref() == Some(PIID_IVECTOR));
    project_collection_create(
        context,
        iface,
        known_types,
        &delegate_names,
        delegate_sigs,
        &mut members,
        &mut imports,
        has_flattened_vector,
    );

    if iface.namespace == "Windows.Foundation"
        && context.metadata_type_name(&iface.namespace, &iface.name) == "IPropertyValue"
        && iface.iid.eq_ignore_ascii_case(IPROPERTY_VALUE_IID)
        && !members.iter().any(|m| match m {
            ProjectedMember::Method(pm) => !pm.is_static && pm.name == "unbox",
            ProjectedMember::Property(pp) => !pp.is_static && pp.name == "unbox",
            _ => false,
        })
    {
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "unbox".into(),
            doc: Some(DocInfo {
                summary: Some(
                    "Unbox this WinRT `IPropertyValue` into its JavaScript representation (borrows `this`)."
                        .into(),
                ),
                deprecated: None,
                returns: None,
                params: vec![(
                    "options".into(),
                    "Pass `{ preserveType: true }` to retain exact WinRT `PropertyType` tags and TypedArrays."
                        .into(),
                )],
            }),
            params: vec![ProjectedParam {
                name: "options".into(),
                ts_type: "UnboxObjectOptions".into(),
                optional: true,
                delegate_wrap: None,
            }],
            argument_kinds: vec![],
            return_type: "WinRtUnboxedObject".into(),
            async_kind: AsyncKind::None,
            is_static: false,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "{}.unboxed(this._obj, this._obj.unbox(options), DynWinRtValue)",
                lifetime_marker("impl")
            )),
            async_convert_v: None,
            progress_convert: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    }

    if crate::codegen::winrt::is_ibuffer_interface(&iface.namespace, &iface.name, &iface.iid) {
        let caster = lifetime_marker("castProjectedValueOwned");
        members.extend(project_ibuffer_members(
            &iface.name,
            &format!(
                "new {0}({caster}(DynWinRtValue.fromBuffer(data), IID_{0}, '{0}'))",
                iface.name
            ),
        ));
    } else if crate::codegen::winrt::is_imemory_buffer_interface(
        &iface.namespace,
        &iface.name,
        &iface.iid,
    ) || required_ifaces.iter().any(|ri| {
        crate::codegen::winrt::is_imemory_buffer_interface(&ri.namespace, &ri.name, &ri.iid)
    }) {
        members.push(ProjectedMember::WithByteView(ByteViewKind::MemoryBuffer));
    } else if crate::codegen::winrt::is_imemory_buffer_reference_interface(
        &iface.namespace,
        &iface.name,
        &iface.iid,
    ) || required_ifaces.iter().any(|ri| {
        crate::codegen::winrt::is_imemory_buffer_reference_interface(
            &ri.namespace,
            &ri.name,
            &ri.iid,
        )
    }) {
        members.push(ProjectedMember::WithByteView(
            ByteViewKind::MemoryBufferReference,
        ));
    }

    if iface.namespace == "Microsoft.UI.Xaml"
        && context.metadata_type_name(&iface.namespace, &iface.name) == "IElementFactory"
    {
        imports[0].symbols.push("DynWinRtElementFactory".into());
        imports.push(ProjectedImport {
            symbols: vec!["IID_UIElement".into()],
            from: "./UIElement.js".into(),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: false,
        });
        let ui_element_iid_expr = ref_marker("IID_UIElement");
        let get_args_ref = ref_marker("ElementFactoryGetArgs");
        let recycle_args_ref = ref_marker("ElementFactoryRecycleArgs");
        members.push(ProjectedMember::Method(ProjectedMethod {
            name: "create".into(),
            doc: Some(DocInfo {
                summary: Some(
                    "Create an IElementFactory backed by synchronous JavaScript callbacks.".into(),
                ),
                deprecated: None,
                returns: None,
                params: vec![],
            }),
            params: vec![
                ProjectedParam {
                    name: "getElement".into(),
                    ts_type:
                        "(args: ElementFactoryGetArgs) => UIElement"
                            .into(),
                    optional: false,
                    delegate_wrap: None,
                },
                ProjectedParam {
                    name: "recycleElement".into(),
                    ts_type:
                        "(args: ElementFactoryRecycleArgs) => void"
                            .into(),
                    optional: false,
                    delegate_wrap: None,
                },
            ],
            argument_kinds: vec![],
            return_type: format!(
                "{} & {{ releaseCallbacks(): void }}",
                iface.name,
            ),
            async_kind: AsyncKind::None,
            is_static: true,
            invoke_expr: String::new(),
            sync_return_expr: Some(format!(
                "(() => {{ const elements = new Map(); const implementation = DynWinRtElementFactory.create({ui_element_iid_expr}, (args) => {{ const element = getElement({get_args_ref}._fromNative(args)); const nativeElement = _unwrap(element); elements.set(nativeElement.identityRaw(), element); return nativeElement; }}, (args) => {{ const projectedArgs = {recycle_args_ref}._fromNative(args); const projectedElement = projectedArgs.element; const identity = _unwrap(projectedElement).identityRaw(); const element = elements.get(identity) ?? projectedElement; elements.delete(identity); const recycleArgs = Object.create(projectedArgs); Object.defineProperty(recycleArgs, 'element', {{ value: element }}); recycleElement(recycleArgs); }}); const factory = new {0}(implementation.toValue()); Object.defineProperty(factory, 'releaseCallbacks', {{ value: () => implementation.releaseCallbacks() }}); return factory; }})()",
                iface.name,
            )),
            async_convert_v: None,
            is_void: false,
            array_return_expr: None,
            delegate_wraps: vec![],
            progress_convert: None,
            js_only: false,
            overload_of: None,
            target_cast_iid: None,
        }));
    }

    let has_parameterized_cast = iface.generic_piid.is_some();
    let needs_unwrap = check_needs_unwrap_simple(&members);
    add_legacy_event_imports(&mut imports, members.iter());

    let doc = build_doc_info(iface.doc.as_deref(), iface.deprecated.as_deref(), None, &[]);
    let implementation =
        super::implementation::project(context, iface, known_types, delegate_type_names);
    if implementation.supported {
        imports[0].symbols.extend([
            "DynWinRtInterfacePlan".into(),
            "DynWinRtImplementation".into(),
            "DynWinRtImplementationHandle".into(),
        ]);
        imports.push(ProjectedImport {
            symbols: vec![
                "DynWinRtImplementationDescriptor".into(),
                "DynWinRtImplementationOptions".into(),
                "DynWinRtImplementationType".into(),
            ],
            from: context.runtime_import_name().into(),
            runtime_only: false,
            dts_only: true,
            is_runtime_package: true,
        });
    }

    let req_closable = required_ifaces
        .iter()
        .find(|ri| ri.iid.eq_ignore_ascii_case(ICLOSABLE_IID))
        .copied();
    let is_closable = iface.iid.eq_ignore_ascii_case(ICLOSABLE_IID) || req_closable.is_some();
    let direct_closable_dispose = if !iface.iid.eq_ignore_ascii_case(ICLOSABLE_IID) {
        req_closable.and_then(|closable_ri| {
            (!closable_close_flattened || iface_has_own_close).then(|| DirectClosableDispose {
                iid_const: format!("IID_{}", closable_ri.name),
                reg_var: format!("_{}", closable_ri.name),
                vtable_index: closable_ri
                    .methods
                    .iter()
                    .find(|m| m.name == "Close")
                    .map(|m| m.vtable_index)
                    .unwrap_or(6),
            })
        })
    } else {
        None
    };

    // Project QI-casting prototype mixin members for standalone non-delegate,
    // non-parameterized interfaces.
    let mut shared_mixin_members = Vec::new();
    if context.is_shared_interface_mixin(iface) {
        let iid_const = format!("IID_{}", iface.name);
        let temp_target = InvokeTarget::TemporaryCast {
            iid_const: &iid_const,
        };
        for method in &iface.methods {
            if should_skip_raw_collection_method(iface, &method.name) {
                continue;
            }
            if let Some(m) = project_instance_method(
                context,
                &iface_var,
                temp_target,
                method,
                known_types,
                &delegate_names,
                Some(iface),
                delegate_sigs,
            ) {
                let keep = match &m {
                    ProjectedMember::Property(p) => !p.is_static,
                    ProjectedMember::Method(pm) => !pm.is_static && !pm.js_only,
                    ProjectedMember::Event(e) => !e.is_static,
                    _ => false,
                };
                if keep {
                    shared_mixin_members.push(m);
                }
            }
        }
        let _ = merge_overload_names(&mut shared_mixin_members);
        add_legacy_event_imports(&mut imports, shared_mixin_members.iter());
    }

    let needs_unwrap = needs_unwrap || shared_mixin_members.iter().any(member_needs_unwrap);

    let mut file = ProjectedFile {
        name: iface.name.clone(),
        flags_helper: context.flags_helper.clone(),
        imports,
        iid_consts,
        registrations,
        structs,
        classes: vec![],
        enums: vec![],
        ifaces: vec![ProjectedIface {
            name: iface.name.clone(),
            doc,
            iid_const: None, // already in file-level iid_consts
            has_static_from: !iface.iid.is_empty() || iface.generic_piid.is_some(),
            has_parameterized_cast,
            members,
            shared_mixin_members,
            is_delegate: false,
            is_closable,
            direct_closable_dispose,
            implementation,
        }],
        delegates: vec![],
        needs_unwrap_helper: needs_unwrap,
        needs_activation_factory: false,
    };
    finalize_projected_file_shared_imports(&mut file);
    file
}

/// Project a standalone WinRT struct into a ProjectedFile.
pub fn project_struct(
    context: &JavaScriptProjectionContext,
    structure: &TypeMeta,
    known_types: &HashSet<String>,
) -> Option<ProjectedFile> {
    let TypeMeta::Struct { name, .. } = structure else {
        return None;
    };
    if name == "HResult" {
        return None;
    }

    let mut all_structs = collect_used_structs_from_struct(structure);
    all_structs.push(structure.clone());

    let scoped = context.with_flags_scope(name, &[], known_types);
    let context = &scoped;

    let mut imports = vec![ProjectedImport {
        symbols: vec![
            "DynWinRtType".into(),
            "DynWinRtValue".into(),
            "DynWinRtStruct".into(),
            "WinGuid".into(),
        ],
        from: context.runtime_import_name().into(),
        runtime_only: false,
        dts_only: false,
        is_runtime_package: true,
    }];

    let mut generic_names = HashSet::new();
    let mut enum_names = BTreeSet::new();
    fn collect_struct_field_enums(typ: &TypeMeta, out: &mut BTreeSet<String>) {
        match typ {
            TypeMeta::Enum { name, .. } => {
                out.insert(name.clone());
            }
            TypeMeta::Parameterized { args, .. } => {
                for arg in args {
                    collect_struct_field_enums(arg, out);
                }
            }
            TypeMeta::Struct { fields, .. } => {
                for field in fields {
                    collect_struct_field_enums(&field.typ, out);
                }
            }
            TypeMeta::Array(inner) => collect_struct_field_enums(inner, out),
            _ => {}
        }
    }

    for s in &all_structs {
        visit_projected_generics(context, s, &mut generic_names);
        collect_struct_field_enums(s, &mut enum_names);
    }

    let mut sorted_generics: Vec<String> = generic_names.into_iter().collect();
    sorted_generics.sort();
    for gname in sorted_generics {
        imports.push(ProjectedImport {
            symbols: vec![gname.clone()],
            from: format!("./{gname}.js"),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: false,
        });
    }
    for ename in enum_names {
        if known_types.contains(&ename) {
            imports.push(ProjectedImport {
                symbols: vec![ename.clone()],
                from: format!("./{ename}.js"),
                runtime_only: false,
                dts_only: true,
                is_runtime_package: false,
            });
        }
    }

    let structs =
        project_structs_or_imports(context, name, &all_structs, known_types, &mut imports);
    let needs_unwrap = structs
        .iter()
        .any(|s| s.pack_body.iter().any(|line| line.contains("_unwrap(")));

    let mut file = ProjectedFile {
        name: name.clone(),
        flags_helper: context.flags_helper.clone(),
        imports,
        iid_consts: vec![],
        registrations: vec![],
        structs,
        classes: vec![],
        enums: vec![],
        ifaces: vec![],
        delegates: vec![],
        needs_unwrap_helper: needs_unwrap,
        needs_activation_factory: false,
    };
    finalize_projected_file_shared_imports(&mut file);
    Some(file)
}

/// Project an enum into a ProjectedFile.
pub fn project_enum(en: &TypeMeta) -> Option<ProjectedFile> {
    project_enum_with_context(&JavaScriptProjectionContext::default(), en)
}

/// Project an enum into a ProjectedFile using `context` for canonical metadata
/// names (when the enum's projected JS identifier differs from its WinMD name).
pub fn project_enum_with_context(
    context: &JavaScriptProjectionContext,
    en: &TypeMeta,
) -> Option<ProjectedFile> {
    let (namespace, name, members_meta, underlying, is_flags, enum_doc, enum_dep) = match en {
        TypeMeta::Enum {
            namespace,
            name,
            members,
            underlying,
            is_flags,
            doc,
            deprecated,
            ..
        } => (
            namespace,
            name,
            members,
            underlying.as_ref(),
            *is_flags,
            doc.as_deref(),
            deprecated.as_deref(),
        ),
        _ => return None,
    };

    let members: Vec<ProjectedEnumMember> = members_meta
        .iter()
        .map(|m| ProjectedEnumMember {
            name: m.name.clone(),
            value: m.numeric_value(underlying),
            doc: m.doc.clone(),
        })
        .collect();

    let full_name = format!(
        "{}.{}",
        namespace,
        context.metadata_type_name(namespace, name)
    );
    let type_expr = format_enum_type_expr("T", &full_name, members_meta, underlying);
    let doc = build_doc_info(enum_doc, enum_dep, None, &[]);

    Some(ProjectedFile {
        name: name.clone(),
        flags_helper: String::new(),
        imports: vec![],
        iid_consts: vec![],
        registrations: vec![],
        structs: vec![],
        classes: vec![],
        enums: vec![ProjectedEnum {
            name: name.clone(),
            is_flags,
            doc,
            members,
            type_expr,
        }],
        ifaces: vec![],
        delegates: vec![],
        needs_unwrap_helper: false,
        needs_activation_factory: false,
    })
}

/// Project a delegate interface into a ProjectedFile.
pub fn project_delegate(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known_types: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_sig_refs: &HashMap<String, Vec<String>>,
) -> ProjectedFile {
    let delegate_type_names: HashSet<String> = delegate_sigs.keys().cloned().collect();
    project_delegate_with_names(
        context,
        iface,
        known_types,
        &delegate_type_names,
        delegate_sigs,
        delegate_sig_refs,
    )
}

fn project_delegate_with_names(
    context: &JavaScriptProjectionContext,
    iface: &InterfaceMeta,
    known_types: &HashSet<String>,
    delegate_type_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_sig_refs: &HashMap<String, Vec<String>>,
) -> ProjectedFile {
    let invoke = iface.methods.iter().find(|m| m.name == "Invoke");
    let param_exprs: Vec<String> = invoke
        .map(|inv| {
            inv.params
                .iter()
                .filter(|p| p.direction == ParamDirection::In)
                .map(|p| ts_dynwinrt_type(context, &p.typ))
                .collect()
        })
        .unwrap_or_default();
    let iid_arg_exprs: Vec<String> = if iface.generic_args.is_empty() {
        param_exprs.clone()
    } else {
        iface
            .generic_args
            .iter()
            .map(|typ| ts_dynwinrt_type(context, typ))
            .collect()
    };

    let iid_rhs =
        if !iface.iid.is_empty() && iface.generic_args.is_empty() && iface.generic_piid.is_none() {
            format!("WinGuid.parse('{}')", iface.iid)
        } else if !iface.iid.is_empty() {
            format!(
                "DynWinRtType.parameterized(WinGuid.parse('{}'), [{}]).iid()",
                iface.iid,
                iid_arg_exprs.join(", ")
            )
        } else {
            "undefined".into()
        };

    let iid_ts_type = if !iface.iid.is_empty() {
        "WinGuid"
    } else {
        "any"
    };

    let input_only = invoke.is_some_and(|invoke| !invoke.has_outputs());
    let param_types_expr = if input_only {
        format!("[{}]", param_exprs.join(", "))
    } else {
        "undefined".into()
    };

    let callback_type = delegate_sigs.get(&iface.name).cloned();

    let used_structs = collect_used_structs_from_iface(iface);
    let mut runtime_symbols = vec![
        "DynWinRtType".into(),
        "WinGuid".into(),
        "DynWinRtValue".into(),
        "DynWinRtDelegate".into(),
    ];
    if !used_structs.is_empty() {
        runtime_symbols.push("DynWinRtStruct".into());
    }
    let identity = super::implementation::DELEGATE_IDENTITY_BINDING;
    let mut imports = vec![
        ProjectedImport {
            symbols: runtime_symbols,
            from: context.runtime_import_name().into(),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: true,
        },
        build_runtime_dts_import(context),
        ProjectedImport {
            symbols: vec![
                "DynWinRtMethodSig".into(),
                "DynWinRtArray".into(),
                "DynWinRtDelegateMethod".into(),
                format!("sameWinrtObject as {identity}"),
            ],
            from: context.runtime_import_name().into(),
            runtime_only: true,
            dts_only: false,
            is_runtime_package: true,
        },
    ];
    if let Some(ref_types) = delegate_sig_refs.get(&iface.name) {
        for rt in ref_types {
            imports.push(ProjectedImport {
                symbols: vec![rt.clone()],
                from: format!("./{}.js", rt),
                runtime_only: false,
                dts_only: true,
                is_runtime_package: false,
            });
        }
    }

    let type_imports = collect_iface_type_imports(iface);
    let mut sorted_imports: Vec<_> = type_imports.iter().collect();
    sorted_imports
        .sort_by(|a, b| (&a.namespace, &a.name, &a.kind).cmp(&(&b.namespace, &b.name, &b.kind)));
    for reference in sorted_imports {
        if known_types.contains(&reference.name)
            && reference.name != iface.name
            && !delegate_sigs.contains_key(&reference.name)
        {
            // Delegate modules never reference an imported interface's `IID_*`
            // (all ABI signatures inline `WinGuid.parse(...)`). Importing only
            // the class/interface symbol avoids eager top-level `require()`
            // cycles with interfaces whose events depend on this delegate.
            imports.push(ProjectedImport {
                symbols: vec![reference.name.clone()],
                from: format!("./{}.js", reference.name),
                runtime_only: false,
                dts_only: false,
                is_runtime_package: false,
            });
        }
    }
    for name in interface_generics(context, iface) {
        if name != iface.name && !delegate_sigs.contains_key(&name) {
            imports.push(ProjectedImport {
                symbols: vec![name.clone()],
                from: format!("./{name}.js"),
                runtime_only: false,
                dts_only: false,
                is_runtime_package: false,
            });
        }
    }
    let projection =
        super::implementation::project_delegate(context, iface, known_types, delegate_type_names);
    let runtime_helpers = ["delegate-create", "delegate-wrap"]
        .into_iter()
        .zip(["Create", "FromValue"])
        .map(|(key, suffix)| context.implementation_helper_name(iface, key, suffix))
        .collect();
    let structs = project_structs_or_imports(
        context,
        &iface.name,
        &used_structs,
        known_types,
        &mut imports,
    );
    let mut file = ProjectedFile {
        name: iface.name.clone(),
        flags_helper: context.flags_helper.clone(),
        imports,
        iid_consts: vec![],
        registrations: vec![],
        structs,
        classes: vec![],
        enums: vec![],
        ifaces: vec![],
        delegates: vec![ProjectedDelegate {
            name: iface.name.clone(),
            iid_rhs,
            iid_ts_type: iid_ts_type.into(),
            has_param_types: invoke.is_some(),
            param_types_expr,
            param_types_ts_type: if input_only {
                "DynWinRtType[]"
            } else {
                "undefined"
            }
            .into(),
            callback_type,
            runtime_helpers,
            projection,
        }],
        needs_unwrap_helper: false,
        needs_activation_factory: false,
    };
    finalize_projected_file_shared_imports(&mut file);
    file
}

// ======================================================================
// Utility helpers
// ======================================================================

/// Returns a dedup key for a SymbolKind so flatten can detect duplicate symbols.
pub fn symbol_dedup_key(kind: &SymbolKind) -> String {
    match kind {
        // toString renders as a plain `toString()` method — use the actual name for dedup
        SymbolKind::ToString { .. } => "toString".into(),
        SymbolKind::ToPrimitive => "Symbol::toPrimitive".into(),
        SymbolKind::ToStringTag { .. } => "Symbol::toStringTag".into(),
        SymbolKind::Iterator { .. } => "Symbol::iterator".into(),
        SymbolKind::CollectionLength => "length".into(),
        SymbolKind::CollectionAt { .. } => "at".into(),
        SymbolKind::CollectionToArray { .. } => "toArray".into(),
        SymbolKind::IteratorNext { .. } => "next".into(),
        SymbolKind::MapIterator { .. } => "Symbol::iterator".into(),
        SymbolKind::MapEntries { .. } => "entries".into(),
        SymbolKind::MapKeys { .. } => "keys".into(),
        SymbolKind::MapValues { .. } => "values".into(),
        SymbolKind::MapForEach { .. } => "forEach".into(),
    }
}

fn build_runtime_import(
    context: &JavaScriptProjectionContext,
    has_structs: bool,
) -> ProjectedImport {
    let mut symbols = vec![
        "DynWinRtType".into(),
        "DynWinRtMethodSig".into(),
        "DynWinRtValue".into(),
        "DynWinRtArray".into(),
    ];
    if has_structs {
        symbols.push("DynWinRtStruct".into());
    }
    symbols.push("DynWinRtDelegate".into());
    symbols.push("WinGuid".into());
    ProjectedImport {
        symbols,
        from: context.runtime_import_name().into(),
        runtime_only: false,
        dts_only: false,
        is_runtime_package: true,
    }
}

fn build_runtime_dts_import(context: &JavaScriptProjectionContext) -> ProjectedImport {
    ProjectedImport {
        symbols: vec![
            "AsyncStatus".into(),
            "WinRtObject".into(),
            "WinRtObjectInput".into(),
            "WinRtAutoBoxable".into(),
            "UnboxObjectOptions".into(),
            "WinRtUnboxedObject".into(),
        ],
        from: context.runtime_import_name().into(),
        runtime_only: false,
        dts_only: true,
        is_runtime_package: true,
    }
}

fn add_legacy_event_imports<'a>(
    imports: &mut Vec<ProjectedImport>,
    members: impl Iterator<Item = &'a ProjectedMember>,
) {
    for member in members {
        if let ProjectedMember::Event(event) = member
            && let Some(legacy) = &event.legacy_callback
        {
            let name = &legacy.delegate_name;
            imports.push(ProjectedImport {
                symbols: vec![format!("IID_{name}"), format!("{name}_PARAM_TYPES")],
                from: format!("./{name}.js"),
                runtime_only: true,
                dts_only: false,
                is_runtime_package: false,
            });
        }
    }
}

fn format_type_import_projected(name: &str, kind: TypeKind) -> ProjectedImport {
    if kind == TypeKind::Interface {
        ProjectedImport {
            symbols: vec![format!("IID_{}", name), name.into()],
            from: format!("./{}.js", name),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: false,
        }
    } else {
        ProjectedImport {
            symbols: vec![name.into()],
            from: format!("./{}.js", name),
            runtime_only: false,
            dts_only: false,
            is_runtime_package: false,
        }
    }
}

fn collect_runtime_delegate_names_from_methods(
    context: &JavaScriptProjectionContext,
    methods: &[MethodMeta],
    known_delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_names: &mut HashSet<String>,
) {
    for parameter in methods.iter().flat_map(|method| &method.params) {
        if parameter.direction != ParamDirection::In {
            continue;
        }
        if let Some(name) =
            supported_delegate_name(context, &parameter.typ, known_delegate_names, delegate_sigs)
        {
            delegate_names.insert(name);
        }
    }
}

fn collect_container_input_delegate_names_from_methods(
    context: &JavaScriptProjectionContext,
    methods: &[MethodMeta],
    known_delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_names: &mut HashSet<String>,
) {
    let mut record = |typ: &TypeMeta| {
        if let Some(name) =
            supported_delegate_name(context, typ, known_delegate_names, delegate_sigs)
        {
            delegate_names.insert(name);
        }
    };
    for method in methods {
        for parameter in get_in_params(method) {
            match &parameter.typ {
                TypeMeta::Array(inner) => record(inner),
                typ => match CollectionInput::from_type(typ) {
                    Some(CollectionInput::Vector(element)) => record(element),
                    Some(
                        CollectionInput::Map(key, value) | CollectionInput::MapView(key, value),
                    ) => {
                        record(key);
                        record(value);
                    }
                    Some(CollectionInput::IterableMap(key, value, pair)) => {
                        record(key);
                        record(value);
                        record(pair);
                    }
                    None => {}
                },
            }
        }
    }
}

fn collect_output_delegate_names_from_methods(
    context: &JavaScriptProjectionContext,
    methods: &[MethodMeta],
    known_delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_names: &mut HashSet<String>,
) {
    for method in methods {
        for parameter in &method.params {
            if parameter.direction != ParamDirection::In {
                collect_output_delegate_names_from_type(
                    context,
                    &parameter.typ,
                    known_delegate_names,
                    delegate_sigs,
                    delegate_names,
                );
            }
        }
        if let Some(return_type) = &method.return_type {
            collect_output_delegate_names_from_type(
                context,
                return_type,
                known_delegate_names,
                delegate_sigs,
                delegate_names,
            );
        }
    }
}

fn collect_output_delegate_names_from_type(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    known_delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
    delegate_names: &mut HashSet<String>,
) {
    if let Some(name) = supported_delegate_name(context, typ, known_delegate_names, delegate_sigs) {
        delegate_names.insert(name);
        return;
    }
    match typ {
        TypeMeta::Array(inner)
        | TypeMeta::AsyncOperation(inner)
        | TypeMeta::AsyncActionWithProgress(inner) => {
            collect_output_delegate_names_from_type(
                context,
                inner,
                known_delegate_names,
                delegate_sigs,
                delegate_names,
            );
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            collect_output_delegate_names_from_type(
                context,
                result,
                known_delegate_names,
                delegate_sigs,
                delegate_names,
            );
            collect_output_delegate_names_from_type(
                context,
                progress,
                known_delegate_names,
                delegate_sigs,
                delegate_names,
            );
        }
        _ => {}
    }
}

fn collect_known_delegate_names_from_methods(
    context: &JavaScriptProjectionContext,
    methods: &[MethodMeta],
    known_delegate_names: &HashSet<String>,
    delegate_names: &mut HashSet<String>,
) {
    for method in methods {
        for parameter in &method.params {
            collect_known_delegate_names_from_type(
                context,
                &parameter.typ,
                known_delegate_names,
                delegate_names,
            );
        }
        if let Some(return_type) = &method.return_type {
            collect_known_delegate_names_from_type(
                context,
                return_type,
                known_delegate_names,
                delegate_names,
            );
        }
    }
}

fn collect_known_delegate_names_from_type(
    context: &JavaScriptProjectionContext,
    typ: &TypeMeta,
    known_delegate_names: &HashSet<String>,
    delegate_names: &mut HashSet<String>,
) {
    match typ {
        TypeMeta::Delegate { name, .. } => {
            delegate_names.insert(name.clone());
        }
        TypeMeta::Interface { name, .. } => {
            if known_delegate_names.contains(name) {
                delegate_names.insert(name.clone());
            }
        }
        TypeMeta::AsyncActionWithProgress(inner)
        | TypeMeta::AsyncOperation(inner)
        | TypeMeta::Array(inner) => {
            collect_known_delegate_names_from_type(
                context,
                inner,
                known_delegate_names,
                delegate_names,
            );
        }
        TypeMeta::AsyncOperationWithProgress(result, progress) => {
            collect_known_delegate_names_from_type(
                context,
                result,
                known_delegate_names,
                delegate_names,
            );
            collect_known_delegate_names_from_type(
                context,
                progress,
                known_delegate_names,
                delegate_names,
            );
        }
        TypeMeta::Parameterized {
            namespace,
            name,
            piid,
            args,
        } => {
            let concrete = context.projected_parameterized_name(namespace, name, piid, args);
            if known_delegate_names.contains(&concrete) {
                delegate_names.insert(concrete);
            }
            for argument in args {
                collect_known_delegate_names_from_type(
                    context,
                    argument,
                    known_delegate_names,
                    delegate_names,
                );
            }
        }
        TypeMeta::RuntimeClass {
            default_interface: Some(interface),
            ..
        } => {
            collect_known_delegate_names_from_type(
                context,
                interface,
                known_delegate_names,
                delegate_names,
            );
        }
        TypeMeta::Struct { fields, .. } => {
            for field in fields {
                collect_known_delegate_names_from_type(
                    context,
                    &field.typ,
                    known_delegate_names,
                    delegate_names,
                );
            }
        }
        _ => {}
    }
}

fn project_params(
    context: &JavaScriptProjectionContext,
    in_params: &[&crate::meta::ParamMeta],
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> Vec<ProjectedParam> {
    project_params_for_method(
        context,
        None,
        None,
        in_params,
        known_types,
        delegate_names,
        delegate_sigs,
    )
}

fn project_params_for_method(
    context: &JavaScriptProjectionContext,
    iface: Option<&InterfaceMeta>,
    method: Option<&MethodMeta>,
    in_params: &[&crate::meta::ParamMeta],
    known_types: &HashSet<String>,
    delegate_names: &HashSet<String>,
    delegate_sigs: &HashMap<String, String>,
) -> Vec<ProjectedParam> {
    in_params
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let mut ts = if method.is_some_and(|m| is_identity_lookup_param(iface, m, idx)) {
                collection_identity_input_ts(
                    context,
                    &p.typ,
                    known_types,
                    delegate_names,
                    delegate_sigs,
                )
            } else {
                projected_param_type_dts(
                    context,
                    &p.typ,
                    known_types,
                    delegate_names,
                    delegate_sigs,
                )
            };
            let mut delegate_wrap = None;
            if let Some(orig_name) =
                supported_delegate_name(context, &p.typ, delegate_names, delegate_sigs)
            {
                let sig = &delegate_sigs[&orig_name];
                let callable =
                    context.delegate_helper_name(&orig_name, "delegate-callable", "Callable");
                ts = format!(
                    "{orig_name} | Omit<{callable}, never> | DynWinRtDelegate | DynWinRtValue"
                );
                delegate_wrap = Some(DelegateWrapInfo {
                    create_function: crate::codegen::winrt::javascript::signature::ref_marker(
                        &context.delegate_helper_name(&orig_name, "delegate-create", "Create"),
                    ),
                    delegate_name: orig_name,
                    callable_type: callable,
                    callback_type: sig.clone(),
                });
            } else if is_projected_delegate_type(context, Some(&p.typ), delegate_names) {
                ts = "DynWinRtValue".to_string();
            }
            ProjectedParam {
                name: to_camel_case(&p.name),
                ts_type: ts,
                optional: false,
                delegate_wrap,
            }
        })
        .collect()
}

fn build_doc_info(
    summary: Option<&str>,
    deprecated: Option<&str>,
    returns: Option<&str>,
    params: &[(&str, &str)],
) -> Option<DocInfo> {
    if summary.is_none() && deprecated.is_none() && returns.is_none() && params.is_empty() {
        return None;
    }
    Some(DocInfo {
        summary: summary.map(|s| s.to_string()),
        deprecated: deprecated.map(|s| s.to_string()),
        returns: returns.map(|s| s.to_string()),
        params: params
            .iter()
            .map(|(n, d)| (n.to_string(), d.to_string()))
            .collect(),
    })
}

fn build_method_doc(method: &MethodMeta, in_params: &[&crate::meta::ParamMeta]) -> Option<DocInfo> {
    let params_display: Vec<(String, String)> = in_params
        .iter()
        .filter_map(|p| {
            crate::codegen::winrt::shared::docs::find_param_doc(&method.param_docs, &p.name)
                .map(|d| (to_camel_case(&p.name), d.to_string()))
        })
        .collect();
    let params_refs: Vec<(&str, &str)> = params_display
        .iter()
        .map(|(n, d)| (n.as_str(), d.as_str()))
        .collect();

    // If XML doc exists, use it
    if method.doc.is_some()
        || method.deprecated.is_some()
        || method.returns_doc.is_some()
        || !params_refs.is_empty()
    {
        return build_doc_info(
            method.doc.as_deref(),
            method.deprecated.as_deref(),
            method.returns_doc.as_deref(),
            &params_refs,
        );
    }

    // Synthesize doc for overloaded methods (names containing "Overload")
    let camel = to_camel_case(&method.name);
    if let Some(summary) = synthesize_overload_doc(&camel, &method.name) {
        return Some(DocInfo {
            summary: Some(summary),
            deprecated: None,
            returns: None,
            params: vec![],
        });
    }

    None
}

/// Generate a helpful doc string for WinRT overloaded method names.
fn synthesize_overload_doc(camel_name: &str, raw_name: &str) -> Option<String> {
    // Pattern: fooOverloadDefault... or fooOverloadDefault
    if !raw_name.contains("Overload") {
        return None;
    }
    // Extract the base method name (before "Overload")
    let base = if let Some(pos) = camel_name.find("Overload") {
        &camel_name[..pos]
    } else {
        return None;
    };
    // Extract the suffix after "Overload" to describe what's defaulted
    let suffix = &camel_name[camel_name.find("Overload").unwrap() + "Overload".len()..];
    if suffix.is_empty() || suffix == "Default" {
        Some(format!("Parameterless overload of `{}`.", base))
    } else if suffix.starts_with("Default") {
        let defaulted = suffix.strip_prefix("Default").unwrap_or(suffix);
        let words = split_pascal_case(defaulted);
        if words.is_empty() {
            Some(format!("Default overload of `{}`.", base))
        } else {
            Some(format!(
                "Overload of `{}` with default {}.",
                base,
                words.join(", ")
            ))
        }
    } else {
        let words = split_pascal_case(suffix);
        Some(format!("Overload of `{}` ({}).", base, words.join(", ")))
    }
}

/// Split PascalCase into lowercase words: "OptionsStartAndCount" → ["options", "start", "count"]
fn split_pascal_case(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for ch in s.chars() {
        if ch.is_uppercase() && !current.is_empty() {
            let word = current.to_lowercase();
            if word != "and" {
                words.push(word);
            }
            current.clear();
        }
        current.push(ch);
    }
    if !current.is_empty() {
        let word = current.to_lowercase();
        if word != "and" {
            words.push(word);
        }
    }
    words
}

fn async_inner_type(rt: Option<&TypeMeta>) -> Option<&TypeMeta> {
    match rt {
        Some(TypeMeta::AsyncOperation(i)) => Some(i),
        Some(TypeMeta::AsyncOperationWithProgress(i, _)) => Some(i),
        _ => None,
    }
}

fn member_prototype_keys(member: &ProjectedMember) -> Vec<String> {
    match member {
        ProjectedMember::Method(m) if !m.is_static => vec![m.name.clone()],
        ProjectedMember::Property(p) if !p.is_static => vec![p.name.clone()],
        ProjectedMember::Event(e) if !e.is_static => {
            let mut keys = Vec::new();
            if !e.subscribe_name.is_empty() {
                let event_name = e
                    .subscribe_name
                    .strip_prefix("on")
                    .unwrap_or(&e.subscribe_name);
                keys.push(e.subscribe_name.clone());
                keys.push(format!("once{event_name}"));
                if e.remove_vtable_index.is_some() {
                    keys.push(format!("off{event_name}"));
                }
            } else if !e.unsubscribe_name.is_empty() {
                keys.push(e.unsubscribe_name.clone());
            }
            keys
        }
        ProjectedMember::Symbol(s) => match &s.kind {
            SymbolKind::ToString { .. } => vec!["toString".into()],
            SymbolKind::CollectionLength => vec!["length".into()],
            SymbolKind::CollectionAt { .. } => vec!["at".into()],
            SymbolKind::CollectionToArray { .. } => vec!["toArray".into()],
            SymbolKind::IteratorNext { .. } => vec!["next".into()],
            SymbolKind::MapEntries { .. } => vec!["entries".into()],
            SymbolKind::MapKeys { .. } => vec!["keys".into()],
            SymbolKind::MapValues { .. } => vec!["values".into()],
            SymbolKind::MapForEach { .. } => vec!["forEach".into()],
            SymbolKind::ToPrimitive
            | SymbolKind::ToStringTag { .. }
            | SymbolKind::Iterator { .. }
            | SymbolKind::MapIterator { .. } => Vec::new(),
        },
        ProjectedMember::Close { .. } => vec!["close".into()],
        ProjectedMember::AsCast => vec!["as".into()],
        ProjectedMember::WithByteView(_) => vec!["withByteView".into()],
        _ => Vec::new(),
    }
}

fn member_needs_unwrap(m: &ProjectedMember) -> bool {
    match m {
        ProjectedMember::Constructor(pc) => pc.body_lines.iter().any(|line| contains_unwrap(line)),
        ProjectedMember::Method(pm) => {
            contains_unwrap(&pm.invoke_expr)
                || pm.sync_return_expr.as_deref().is_some_and(contains_unwrap)
        }
        ProjectedMember::Property(pp) => {
            contains_unwrap(&pp.getter_expr)
                || pp.setter_line.as_deref().is_some_and(contains_unwrap)
        }
        ProjectedMember::Event(pe) => pe
            .legacy_callback
            .as_ref()
            .is_some_and(|legacy| contains_unwrap(&legacy.callback)),
        _ => false,
    }
}

fn check_needs_unwrap_simple(members: &[ProjectedMember]) -> bool {
    members.iter().any(member_needs_unwrap)
}

fn contains_unwrap(s: &str) -> bool {
    s.contains("_unwrap(")
}

/// Collect delegate wraps from projected params into (param_name, delegate_name) pairs.
fn collect_delegate_wraps(params: &[ProjectedParam]) -> Vec<(String, String)> {
    params
        .iter()
        .filter_map(|p| {
            p.delegate_wrap
                .as_ref()
                .map(|dw| (p.name.clone(), dw.delegate_name.clone()))
        })
        .collect()
}

/// Replace `_unwrap(paramName)` with `_{paramName}_d` in invoke expressions for delegate params.
fn rewrite_delegate_args_in_expr(expr: &str, params: &[ProjectedParam]) -> String {
    let mut result = expr.to_string();
    for p in params {
        if p.delegate_wrap.is_some() {
            let from = format!("_unwrap({})", p.name);
            let to = format!("_{}_d", p.name);
            result = result.replace(&from, &to);
        }
    }
    result
}

/// Rename methods that have `overload_of` set, or whose name ends with digits
/// and a base-name sibling exists, to use the base name.
/// E.g. `generateResponseAsync2` becomes `generateResponseAsync` when
/// `generateResponseAsync` already exists in the same member list.
/// Return the original instance methods as interface-compatible aliases.
fn merge_overload_names(members: &mut [ProjectedMember]) -> Vec<ProjectedMethod> {
    let interface_names = members
        .iter()
        .map(|member| match member {
            ProjectedMember::Method(method) if !method.is_static && !method.js_only => {
                Some(method.name.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();

    // First pass: apply explicit overload_of
    for member in members.iter_mut() {
        if let ProjectedMember::Method(method) = member {
            if let Some(ref base_name) = method.overload_of {
                method.name = base_name.clone();
            }
        }
    }

    // Second pass: detect numeric suffix patterns (e.g. foo2, foo3 when foo exists)
    let all_names: std::collections::HashSet<String> = members
        .iter()
        .filter_map(|m| {
            if let ProjectedMember::Method(method) = m {
                Some(method.name.clone())
            } else {
                None
            }
        })
        .collect();

    for member in members.iter_mut() {
        if let ProjectedMember::Method(method) = member {
            let name = &method.name;
            // Strip trailing digits to find base name
            let base = name.trim_end_matches(|c: char| c.is_ascii_digit());
            if base.len() < name.len()
                && !base.is_empty()
                && all_names.contains(base)
                && base != name
            {
                method.name = base.to_string();
            }
        }
    }

    members
        .iter()
        .zip(interface_names)
        .filter_map(|(member, interface_name)| {
            let ProjectedMember::Method(method) = member else {
                return None;
            };
            let interface_name = interface_name?;
            if method.name == interface_name {
                return None;
            }
            let mut alias = method.clone();
            alias.name = interface_name;
            alias.overload_of = None;
            Some(alias)
        })
        .collect()
}
