// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python naming and identifier helpers.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::super::shared::implementation_symbols::{
    HelperOwner, ImplementationHelper, allocate_helpers, allocate_single_owner_helpers,
    interface_helpers,
};
use crate::meta::{InterfaceMeta, MethodMeta};
use crate::types::{TypeIdentity, TypeIdentityKind, TypeKind, TypeMeta, TypeRef};

pub type PythonTypeIdentity = TypeIdentity;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PythonSupportSymbol {
    ObjectInput,
    ObjectReturn,
    ObjectInputValue,
    MappingInput,
    CovariantMapping,
    MappingKey,
    MappingDefault,
    AsInterface,
    InvokeIid,
    UnboxObject,
    ProjectObject,
    ProjectClass,
    WrapUnsealedValues,
    BoxObjectInput,
    CanBoxObject,
    ReleaseTemps,
    CollectionItem,
    StringResult,
    BoxObject,
    PropertyType,
    CanCast,
    LegacyCall,
    LegacyIntGuard,
    ProjectedBase,
    RuntimeClassBase,
    InterfaceBase,
    UnsupportedInterfaceBase,
    ImplementableInterfaceBase,
    ActivationFactory,
    ActivateInstance,
    CachedFactory,
    BindMethod,
    MakeSlotGetter,
    MakeSharedSlotGetter,
    MakeLazyGetattr,
    LazyReg,
    ExactWrap,
    CtorError,
    BoxReference,
    UnboxReference,
    StructReplace,
    Deprecated,
}

impl PythonSupportSymbol {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::ObjectInput => "_DynWinRTObject",
            Self::ObjectReturn => "_DynWinRTObjectReturn",
            Self::ObjectInputValue => "_DynWinRTObjectInput",
            Self::MappingInput => "_SupportsKeysAndGetItem",
            Self::CovariantMapping => "_DynWinRTMapping",
            Self::MappingKey => "_MapUpdateKeyT",
            Self::MappingDefault => "_MapDefaultT",
            Self::AsInterface => "_dynwinrt_as_interface",
            Self::InvokeIid => "_dynwinrt_invoke_iid",
            Self::UnboxObject => "_dynwinrt_unbox_object",
            Self::ProjectObject => "_dynwinrt_project_object",
            Self::ProjectClass => "_dynwinrt_project_class",
            Self::WrapUnsealedValues => "_dynwinrt_wrap_unsealed_values",
            Self::BoxObjectInput => "_dynwinrt_box_object_input",
            Self::CanBoxObject => "_dynwinrt_can_box_object",
            Self::ReleaseTemps => "_dynwinrt_release_temps",
            Self::CollectionItem => "_dynwinrt_collection_item",
            Self::StringResult => "_dynwinrt_string",
            Self::BoxObject => "_dynwinrt_to_winrt_object",
            Self::PropertyType => "_dynwinrt_property_type",
            Self::CanCast => "_dynwinrt_can_cast",
            Self::LegacyCall => "_dynwinrt_legacy_call",
            Self::LegacyIntGuard => "_dynwinrt_legacy_int_guard",
            Self::ProjectedBase => "_ProjectedBase",
            Self::RuntimeClassBase => "_RuntimeClassBase",
            Self::InterfaceBase => "_InterfaceBase",
            Self::UnsupportedInterfaceBase => "_UnsupportedInterfaceBase",
            Self::ImplementableInterfaceBase => "_ImplementableInterfaceBase",
            Self::ActivationFactory => "_dynwinrt_activation_factory",
            Self::ActivateInstance => "_dynwinrt_activate_instance",
            Self::CachedFactory => "_dynwinrt_cached_factory",
            Self::BindMethod => "_dynwinrt_bind_method",
            Self::MakeSlotGetter => "_dynwinrt_make_slot_getter",
            Self::MakeSharedSlotGetter => "_dynwinrt_make_shared_slot_getter",
            Self::MakeLazyGetattr => "_dynwinrt_make_lazy_getattr",
            Self::LazyReg => "_dynwinrt_lazy_reg",
            Self::ExactWrap => "_dynwinrt_exact_wrap",
            Self::CtorError => "_dynwinrt_ctor_error",
            Self::BoxReference => "_dynwinrt_box_reference",
            Self::UnboxReference => "_dynwinrt_unbox_reference",
            Self::StructReplace => "_dynwinrt_struct_replace",
            Self::Deprecated => "_dynwinrt_deprecated",
        }
    }
}

fn argument_iid_names<'a>(methods: impl IntoIterator<Item = &'a MethodMeta>) -> BTreeSet<String> {
    let mut constants = Vec::new();
    for method in methods {
        for param in crate::codegen::winrt::shared::imports::get_in_params(method) {
            super::signature::py_collect_argument_iid_consts(&param.typ, &mut constants);
        }
    }
    constants.into_iter().map(|(name, _)| name).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PythonSymbol {
    Type,
    Like,
    Identity,
    Pack,
    Unpack,
    TypeConstant,
    PrivatePack,
    PrivateUnpack,
    StructArgument,
    StructFields,
    StructFromFields,
    PrivateTypeConstant,
    Registration,
}

impl PythonSymbol {
    fn named(self, name: &str) -> String {
        match self {
            Self::Type => name.into(),
            Self::Like => format!("{name}Like"),
            Self::Identity => format!("_{name}Identity"),
            Self::Pack => format!("pack_{}", to_snake_case(name)),
            Self::Unpack => format!("unpack_{}", to_snake_case(name)),
            Self::TypeConstant => format!("{name}_TYPE"),
            Self::PrivatePack => format!("_pack_{}", to_snake_case(name)),
            Self::PrivateUnpack => format!("_unpack_{}", to_snake_case(name)),
            Self::StructArgument => format!("_struct_arg_{}", to_snake_case(name)),
            Self::StructFields => format!("_struct_fields_{}", to_snake_case(name)),
            Self::StructFromFields => format!("_struct_from_fields_{}", to_snake_case(name)),
            Self::PrivateTypeConstant => format!("_{name}_TYPE"),
            Self::Registration => format!("_{name}"),
        }
    }

    fn is_registration(self) -> bool {
        matches!(self, Self::Registration)
    }
}

pub(crate) const STRUCT_SYMBOLS: [PythonSymbol; 10] = [
    PythonSymbol::Type,
    PythonSymbol::TypeConstant,
    PythonSymbol::Pack,
    PythonSymbol::Unpack,
    PythonSymbol::PrivateTypeConstant,
    PythonSymbol::PrivatePack,
    PythonSymbol::PrivateUnpack,
    PythonSymbol::StructArgument,
    PythonSymbol::StructFields,
    PythonSymbol::StructFromFields,
];

pub(super) fn py_struct_export_names(typ: &TypeMeta) -> Vec<String> {
    let TypeMeta::Struct { name, .. } = typ else {
        return Vec::new();
    };
    STRUCT_SYMBOLS[..4]
        .iter()
        .filter(|role| {
            **role != PythonSymbol::Type || super::native_types::foundation_type(typ).is_none()
        })
        .map(|role| role.named(name))
        .collect()
}

pub(super) fn format_py_type_import(
    context: &PythonProjectionContext,
    namespace: &str,
    name: &str,
    kind: TypeKind,
) -> String {
    let identity_kind = match kind {
        TypeKind::Class => TypeIdentityKind::Class,
        TypeKind::Enum => TypeIdentityKind::Enum,
        TypeKind::Interface => TypeIdentityKind::Interface,
    };
    let identity = TypeIdentity::named(identity_kind, namespace, name);
    let module = context.implementation_module(&identity);
    let type_import = context.symbol_import(&identity, PythonSymbol::Type);
    let names = match kind {
        TypeKind::Interface => {
            let declaration = format!("IID_{}", context.projected_name(&identity));
            let reference = format!("IID_{}", context.reference_name(&identity));
            let iid = if declaration == reference {
                declaration
            } else {
                format!("{declaration} as {reference}")
            };
            let like = if namespace == crate::meta::WINDOWS_FOUNDATION_COLLECTIONS_NAMESPACE
                && name == "IPropertySet"
            {
                let declared_like = format!("{}Like", context.projected_name(&identity));
                let reference_like = format!("{}Like", context.reference_name(&identity));
                if declared_like == reference_like {
                    format!(", {declared_like}")
                } else {
                    format!(", {declared_like} as {reference_like}")
                }
            } else {
                String::new()
            };
            format!("{iid}, {type_import}{like}")
        }
        TypeKind::Class => format!(
            "{type_import}, {}",
            context.symbol_import(&identity, PythonSymbol::Like)
        ),
        TypeKind::Enum => type_import,
    };
    format!("from .{module} import {names}  # noqa: F401\n")
}

pub(super) fn format_py_interface_reexport(
    context: &PythonProjectionContext,
    namespace: &str,
    name: &str,
) -> String {
    let identity = TypeIdentity::named(TypeIdentityKind::Interface, namespace, name);
    let module = context.implementation_module(&identity);
    let declared_name = context.projected_name(&identity);
    let reference_name = context.reference_name(&identity);
    format!(
        "from .{module} import IID_{declared_name} as IID_{reference_name}, {declared_name} as {reference_name}  # noqa: F401\n"
    )
}

#[derive(Clone, Debug)]
struct PythonProjection {
    implementation_module: String,
    projected_name: String,
    public_module: String,
    reference_name: String,
}

// Reserve __pycache__ (12), the optimized CPython 3.11-3.14 suffix (22), and
// _write_atomic's "." + a 64-bit decimal id (21). A 130-unit site-packages root,
// 16-unit package name and two separators then fit within 259 UTF-16 units.
const PYTHON_MODULE_PATH_BUDGET: usize = 56;
const MAX_PYTHON_NAMESPACE_COMPONENT_LENGTH: usize = 120;
const MODULE_HASH_HEX_LENGTH: usize = 16;
const MIN_HASHED_MODULE_BUDGET: usize = 19; // _t_ + hash

fn stable_module_hash(value: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn shorten_module_component_with_hash_input(
    value: &str,
    hash_input: &str,
    budget: usize,
) -> String {
    let budget = budget.max(MIN_HASHED_MODULE_BUDGET);
    if value.encode_utf16().count() <= budget {
        return value.to_string();
    }
    let prefix_length = budget - MODULE_HASH_HEX_LENGTH - 1;
    let mut length = 0;
    let prefix = value
        .chars()
        .take_while(|character| {
            length += character.len_utf16();
            length <= prefix_length
        })
        .collect::<String>()
        .trim_end_matches('_')
        .to_string();
    let prefix = if prefix.is_empty() { "_t" } else { &prefix };
    format!("{prefix}_{:016x}", stable_module_hash(hash_input))
}

fn shorten_module_component(value: &str) -> String {
    shorten_module_component_with_hash_input(value, value, PYTHON_MODULE_PATH_BUDGET)
}

fn identity_kind_name(kind: TypeIdentityKind) -> &'static str {
    match kind {
        TypeIdentityKind::Class => "class",
        TypeIdentityKind::Delegate => "delegate",
        TypeIdentityKind::Enum => "enum",
        TypeIdentityKind::Interface => "interface",
        TypeIdentityKind::Struct => "struct",
    }
}

fn legacy_projected_name(identity: &PythonTypeIdentity) -> String {
    match identity {
        TypeIdentity::Primitive { name } | TypeIdentity::Named { name, .. } => name.clone(),
        TypeIdentity::ClosedGeneric {
            name, arguments, ..
        } => format!(
            "{}_{}",
            name.split('`').next().unwrap_or(name),
            arguments
                .iter()
                .map(legacy_projected_name)
                .collect::<Vec<_>>()
                .join("_")
        ),
        TypeIdentity::Array { element } => {
            format!("Array_{}", legacy_projected_name(element))
        }
        TypeIdentity::AsyncAction => "IAsyncAction".to_string(),
        TypeIdentity::AsyncActionWithProgress { progress } => {
            format!(
                "IAsyncActionWithProgress_{}",
                legacy_projected_name(progress)
            )
        }
        TypeIdentity::AsyncOperation { result } => {
            format!("IAsyncOperation_{}", legacy_projected_name(result))
        }
        TypeIdentity::AsyncOperationWithProgress { result, progress } => format!(
            "IAsyncOperationWithProgress_{}_{}",
            legacy_projected_name(result),
            legacy_projected_name(progress)
        ),
    }
}

fn sanitize_symbol_component(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut previous_underscore = false;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            result.push(character);
            previous_underscore = false;
        } else if !previous_underscore {
            result.push('_');
            previous_underscore = true;
        }
    }
    let result = result.trim_matches('_');
    if result.is_empty() {
        return "Type".to_string();
    }
    if result.as_bytes()[0].is_ascii_digit() {
        format!("_{result}")
    } else {
        result.to_string()
    }
}

fn semantic_qualifier(identity: &PythonTypeIdentity) -> String {
    match identity {
        TypeIdentity::Primitive { name } => sanitize_symbol_component(name),
        TypeIdentity::Named {
            kind,
            namespace,
            name,
        } => sanitize_symbol_component(&format!(
            "{}_{}_{}",
            namespace,
            name,
            identity_kind_name(*kind)
        )),
        TypeIdentity::ClosedGeneric {
            kind,
            namespace,
            name,
            arguments,
        } => sanitize_symbol_component(&format!(
            "{}_{}_{}_{}",
            namespace,
            name,
            identity_kind_name(*kind),
            arguments
                .iter()
                .map(semantic_qualifier)
                .collect::<Vec<_>>()
                .join("_")
        )),
        TypeIdentity::Array { element } => {
            format!("Array_{}", semantic_qualifier(element))
        }
        TypeIdentity::AsyncAction => "IAsyncAction".to_string(),
        TypeIdentity::AsyncActionWithProgress { progress } => {
            format!("IAsyncActionWithProgress_{}", semantic_qualifier(progress))
        }
        TypeIdentity::AsyncOperation { result } => {
            format!("IAsyncOperation_{}", semantic_qualifier(result))
        }
        TypeIdentity::AsyncOperationWithProgress { result, progress } => format!(
            "IAsyncOperationWithProgress_{}_{}",
            semantic_qualifier(result),
            semantic_qualifier(progress)
        ),
    }
}

pub fn python_identity_display_name(identity: &PythonTypeIdentity) -> String {
    match identity {
        TypeIdentity::Primitive { name } => name.clone(),
        TypeIdentity::Named {
            kind,
            namespace,
            name,
        } => format!("{namespace}.{name} ({})", identity_kind_name(*kind)),
        TypeIdentity::ClosedGeneric {
            kind,
            namespace,
            name,
            arguments,
        } => format!(
            "{}.{}<{}> ({})",
            namespace,
            name,
            arguments
                .iter()
                .map(python_identity_display_name)
                .collect::<Vec<_>>()
                .join(", "),
            identity_kind_name(*kind)
        ),
        TypeIdentity::Array { element } => {
            format!("{}[]", python_identity_display_name(element))
        }
        TypeIdentity::AsyncAction => "Windows.Foundation.IAsyncAction".to_string(),
        TypeIdentity::AsyncActionWithProgress { progress } => format!(
            "Windows.Foundation.IAsyncActionWithProgress<{}>",
            python_identity_display_name(progress)
        ),
        TypeIdentity::AsyncOperation { result } => format!(
            "Windows.Foundation.IAsyncOperation<{}>",
            python_identity_display_name(result)
        ),
        TypeIdentity::AsyncOperationWithProgress { result, progress } => format!(
            "Windows.Foundation.IAsyncOperationWithProgress<{}, {}>",
            python_identity_display_name(result),
            python_identity_display_name(progress)
        ),
    }
}

fn collect_named_identity_counts(
    identity: &PythonTypeIdentity,
    identities: &mut HashMap<String, HashSet<PythonTypeIdentity>>,
) {
    match identity {
        TypeIdentity::Named { name, .. } => {
            identities
                .entry(name.clone())
                .or_default()
                .insert(identity.clone());
        }
        TypeIdentity::ClosedGeneric { arguments, .. } => {
            for argument in arguments {
                collect_named_identity_counts(argument, identities);
            }
        }
        TypeIdentity::Array { element } => collect_named_identity_counts(element, identities),
        TypeIdentity::AsyncActionWithProgress { progress } => {
            collect_named_identity_counts(progress, identities)
        }
        TypeIdentity::AsyncOperation { result } => {
            collect_named_identity_counts(result, identities)
        }
        TypeIdentity::AsyncOperationWithProgress { result, progress } => {
            collect_named_identity_counts(result, identities);
            collect_named_identity_counts(progress, identities);
        }
        TypeIdentity::Primitive { .. } | TypeIdentity::AsyncAction => {}
    }
}

fn qualified_argument_name(
    identity: &PythonTypeIdentity,
    ambiguous_named_types: &HashSet<String>,
) -> String {
    match identity {
        TypeIdentity::Named {
            kind,
            namespace,
            name,
        } if ambiguous_named_types.contains(name) => sanitize_symbol_component(&format!(
            "{}_{}_{}",
            namespace,
            name,
            identity_kind_name(*kind)
        )),
        TypeIdentity::ClosedGeneric {
            name, arguments, ..
        } => format!(
            "{}_{}",
            name,
            arguments
                .iter()
                .map(|argument| qualified_argument_name(argument, ambiguous_named_types))
                .collect::<Vec<_>>()
                .join("_")
        ),
        TypeIdentity::Array { element } => format!(
            "Array_{}",
            qualified_argument_name(element, ambiguous_named_types)
        ),
        _ => legacy_projected_name(identity),
    }
}

fn projected_names(
    identities: &BTreeSet<PythonTypeIdentity>,
    externally_ambiguous_named_types: &HashSet<String>,
) -> HashMap<PythonTypeIdentity, String> {
    let mut named_identity_counts = HashMap::<String, HashSet<PythonTypeIdentity>>::new();
    for identity in identities {
        collect_named_identity_counts(identity, &mut named_identity_counts);
    }
    let mut ambiguous_named_types = named_identity_counts
        .into_iter()
        .filter(|(_, identities)| identities.len() > 1)
        .map(|(name, _)| name)
        .collect::<HashSet<_>>();
    ambiguous_named_types.extend(externally_ambiguous_named_types.iter().cloned());

    let mut groups = BTreeMap::<String, Vec<&PythonTypeIdentity>>::new();
    for identity in identities {
        groups
            .entry(legacy_projected_name(identity))
            .or_default()
            .push(identity);
    }

    let mut result = HashMap::new();
    for (legacy_name, group) in groups {
        let intrinsic_names = group
            .iter()
            .map(|identity| {
                (
                    *identity,
                    if matches!(identity, TypeIdentity::ClosedGeneric { .. }) {
                        qualified_argument_name(identity, &ambiguous_named_types)
                    } else {
                        legacy_projected_name(identity)
                    },
                )
            })
            .collect::<Vec<_>>();
        let intrinsic_names_are_unique = intrinsic_names
            .iter()
            .map(|(_, name)| to_snake_case(name))
            .collect::<HashSet<_>>()
            .len()
            == intrinsic_names.len();
        if intrinsic_names_are_unique
            && intrinsic_names.iter().any(|(_, name)| name != &legacy_name)
        {
            for (identity, name) in intrinsic_names {
                result.insert(identity.clone(), name);
            }
            continue;
        }

        let namespaces = group
            .iter()
            .filter_map(|identity| identity.namespace())
            .collect::<HashSet<_>>();
        let safely_separated_by_namespace = namespaces.len() == group.len()
            && group.iter().all(|identity| identity.namespace().is_some());
        if group.len() == 1 || safely_separated_by_namespace {
            for identity in group {
                result.insert(identity.clone(), legacy_name.clone());
            }
            continue;
        }

        let mut candidate_owners = HashMap::<String, &PythonTypeIdentity>::new();
        for identity in group {
            let mut candidate = format!("{}_{}", legacy_name, semantic_qualifier(identity));
            let normalized = to_snake_case(&candidate);
            if let Some(existing) = candidate_owners.get(&normalized)
                && *existing != identity
            {
                candidate.push_str(&format!(
                    "_{:016x}",
                    stable_module_hash(&identity.canonical_key())
                ));
            }
            candidate_owners.insert(to_snake_case(&candidate), identity);
            result.insert(identity.clone(), candidate);
        }
    }
    result
}

fn qualified_module_name(
    identity: &PythonTypeIdentity,
    namespace: &str,
    projected_name: &str,
) -> String {
    let namespace = python_namespace_segments(namespace).join("__");
    let candidate = if namespace.is_empty() {
        to_snake_case(projected_name)
    } else {
        format!("{namespace}__{}", to_snake_case(projected_name))
    };
    shorten_module_component_with_hash_input(
        &candidate,
        &identity.canonical_key(),
        PYTHON_MODULE_PATH_BUDGET,
    )
}

fn unqualified_module_name(identity: &PythonTypeIdentity, projected_name: &str) -> String {
    shorten_module_component_with_hash_input(
        &to_snake_case(projected_name),
        &identity.canonical_key(),
        PYTHON_MODULE_PATH_BUDGET,
    )
}

fn public_module_name(identity: &PythonTypeIdentity, projected_name: &str) -> String {
    public_module_name_with_hash_input(
        identity.namespace().unwrap_or_default(),
        projected_name,
        &identity.canonical_key(),
    )
}

fn public_module_name_with_hash_input(
    namespace: &str,
    projected_name: &str,
    hash_input: &str,
) -> String {
    let namespace = python_namespace_segments(namespace).join("\\");
    let namespace_length = namespace.encode_utf16().count() + usize::from(!namespace.is_empty());
    // Very deep metadata namespaces can exceed the budget even with a minimal
    // basename. Keep their hierarchy intact; the final-path diagnostic still applies.
    shorten_module_component_with_hash_input(
        &to_snake_case(projected_name),
        hash_input,
        PYTHON_MODULE_PATH_BUDGET.saturating_sub(namespace_length),
    )
}

#[derive(Clone, Debug, Default)]
struct PythonSharedProjection {
    projections: HashMap<PythonTypeIdentity, PythonProjection>,
    aliases: HashMap<PythonTypeIdentity, PythonTypeIdentity>,
    compatibility_counts: HashMap<String, usize>,
    by_ns_and_projected_name: HashMap<(String, String), PythonTypeIdentity>,
    known_named_types: HashSet<(String, String)>,
    projected_name_set: HashSet<String>,
}

/// Explicit, immutable naming and lookup state for one Python projection.
#[derive(Clone, Debug, Default)]
pub struct PythonProjectionContext {
    packaged: bool,
    emit_runtime_xml_docs: bool,
    raw_object_returns: bool,
    shared: Arc<PythonSharedProjection>,
    implementation_helpers: Arc<BTreeMap<String, Vec<ImplementationHelper>>>,
    local_reference_overrides: HashMap<PythonTypeIdentity, String>,
    pub(super) local_class: Option<PythonTypeIdentity>,
    module_symbols: HashMap<(PythonTypeIdentity, PythonSymbol), String>,
    module_support_symbols: HashMap<PythonSupportSymbol, String>,
    module_argument_iids: HashMap<String, String>,
    // Shared by module contexts, which clone the projection state.
    delegate_invokes: Arc<HashMap<PythonTypeIdentity, MethodMeta>>,
    callable_delegates: Arc<HashSet<PythonTypeIdentity>>,
    unsealed_classes: Arc<HashSet<PythonTypeIdentity>>,
    sealed_default_iids: Arc<HashMap<PythonTypeIdentity, String>>,
}

impl PythonProjectionContext {
    pub fn new(
        identities: impl IntoIterator<Item = PythonTypeIdentity>,
        packaged: bool,
    ) -> Result<Self, String> {
        Self::new_with_ambiguities(identities, packaged, std::iter::empty())
    }

    pub fn new_with_ambiguities(
        identities: impl IntoIterator<Item = PythonTypeIdentity>,
        packaged: bool,
        ambiguous_named_types: impl IntoIterator<Item = String>,
    ) -> Result<Self, String> {
        let identities = identities.into_iter().collect::<BTreeSet<_>>();
        let ambiguous_named_types = ambiguous_named_types.into_iter().collect::<HashSet<_>>();
        let projected_names = projected_names(&identities, &ambiguous_named_types);
        let mut projected_name_counts = HashMap::<String, usize>::new();
        for name in projected_names.values() {
            *projected_name_counts.entry(name.clone()).or_default() += 1;
        }
        let mut projections = HashMap::new();
        let mut aliases = HashMap::new();
        let mut compatibility_counts = HashMap::new();
        let mut module_owners = HashMap::<String, PythonTypeIdentity>::new();
        let mut public_module_owners = HashMap::<String, PythonTypeIdentity>::new();

        for identity in &identities {
            *compatibility_counts
                .entry(legacy_projected_name(identity))
                .or_default() += 1;
            if identity.kind() == Some(TypeIdentityKind::Delegate) {
                aliases.insert(
                    identity.with_kind(TypeIdentityKind::Interface),
                    identity.clone(),
                );
            }
        }

        for identity in identities {
            let namespace = identity.namespace().ok_or_else(|| {
                format!(
                    "Python generated type identity must be named: {}",
                    python_identity_display_name(&identity)
                )
            })?;
            let projected_name = projected_names[&identity].clone();
            let public_module = public_module_name(&identity, &projected_name);
            let compatibility_name = legacy_projected_name(&identity);
            let reference_name = if projected_name_counts
                .get(&projected_name)
                .copied()
                .unwrap_or_default()
                > 1
                || (ambiguous_named_types.contains(&compatibility_name)
                    && matches!(identity, TypeIdentity::Named { .. }))
            {
                semantic_qualifier(&identity)
            } else {
                projected_name.clone()
            };
            let implementation_module = if packaged
                || matches!(
                    identity,
                    TypeIdentity::Named {
                        kind: TypeIdentityKind::Class
                            | TypeIdentityKind::Enum
                            | TypeIdentityKind::Interface
                            | TypeIdentityKind::Struct,
                        ..
                    }
                ) {
                qualified_module_name(&identity, namespace, &projected_name)
            } else {
                unqualified_module_name(&identity, &projected_name)
            };

            if let Some(existing) =
                module_owners.insert(implementation_module.clone(), identity.clone())
                && existing != identity
            {
                return Err(format!(
                    "Python implementation module collision: `{}` and `{}` both normalize to \
                     `{implementation_module}.py`",
                    python_identity_display_name(&existing),
                    python_identity_display_name(&identity)
                ));
            }
            let public_key = format!(
                "{}/{}",
                python_namespace_segments(namespace).join("/"),
                public_module
            );
            if let Some(existing) =
                public_module_owners.insert(public_key.clone(), identity.clone())
                && existing != identity
            {
                return Err(format!(
                    "Python public module collision: `{}` and `{}` both normalize to \
                     `{public_key}.py`",
                    python_identity_display_name(&existing),
                    python_identity_display_name(&identity)
                ));
            }

            projections.insert(
                identity,
                PythonProjection {
                    implementation_module,
                    projected_name,
                    public_module,
                    reference_name,
                },
            );
        }

        let mut by_ns_and_projected_name = HashMap::with_capacity(projections.len());
        let mut known_named_types = HashSet::with_capacity(projections.len());
        let mut projected_name_set = HashSet::with_capacity(projections.len());
        for (identity, projection) in &projections {
            projected_name_set.insert(projection.projected_name.clone());
            if let Some(namespace) = identity.namespace() {
                by_ns_and_projected_name
                    .entry((namespace.to_string(), projection.projected_name.clone()))
                    .or_insert_with(|| identity.clone());
                if let Some(name) = identity.definition_name() {
                    known_named_types.insert((namespace.to_string(), name.to_string()));
                }
            }
        }

        Ok(Self {
            packaged,
            emit_runtime_xml_docs: false,
            raw_object_returns: false,
            shared: Arc::new(PythonSharedProjection {
                projections,
                aliases,
                compatibility_counts,
                by_ns_and_projected_name,
                known_named_types,
                projected_name_set,
            }),
            implementation_helpers: Arc::default(),
            local_reference_overrides: HashMap::new(),
            local_class: None,
            module_symbols: HashMap::new(),
            module_support_symbols: HashMap::new(),
            module_argument_iids: HashMap::new(),
            delegate_invokes: Arc::default(),
            callable_delegates: Arc::default(),
            unsealed_classes: Arc::default(),
            sealed_default_iids: Arc::default(),
        })
    }

    pub fn packaged(
        identities: impl IntoIterator<Item = PythonTypeIdentity>,
    ) -> Result<Self, String> {
        Self::new(identities, true)
    }

    pub fn packaged_with_ambiguities(
        identities: impl IntoIterator<Item = PythonTypeIdentity>,
        ambiguous_named_types: impl IntoIterator<Item = String>,
    ) -> Result<Self, String> {
        Self::new_with_ambiguities(identities, true, ambiguous_named_types)
    }

    pub fn standalone(
        identities: impl IntoIterator<Item = PythonTypeIdentity>,
    ) -> Result<Self, String> {
        Self::new(identities, false)
    }

    pub fn is_packaged(&self) -> bool {
        self.packaged
    }

    fn imported_type_symbols(
        &self,
        references: impl IntoIterator<Item = TypeRef>,
        generics: impl IntoIterator<Item = PythonTypeIdentity>,
    ) -> Vec<(PythonTypeIdentity, PythonSymbol)> {
        let mut symbols = Vec::new();
        for reference in references {
            if !self.is_known_ref(&reference) {
                continue;
            }
            let kind = match reference.kind {
                TypeKind::Class => TypeIdentityKind::Class,
                TypeKind::Enum => TypeIdentityKind::Enum,
                TypeKind::Interface => TypeIdentityKind::Interface,
            };
            let identity = self.normalize_identity(&TypeIdentity::named(
                kind,
                reference.namespace,
                reference.name,
            ));
            if identity.kind() == Some(TypeIdentityKind::Delegate) {
                continue;
            }
            symbols.push((identity.clone(), PythonSymbol::Type));
            if kind == TypeIdentityKind::Class {
                symbols.push((identity, PythonSymbol::Like));
            }
        }
        for identity in generics {
            let identity = self.normalize_identity(&identity);
            if identity.kind() != Some(TypeIdentityKind::Delegate) {
                symbols.push((identity, PythonSymbol::Type));
            }
        }
        symbols
    }

    pub(super) fn for_class_module(
        &self,
        class: &crate::meta::ClassMeta,
        structs: &[TypeMeta],
    ) -> Cow<'_, Self> {
        use crate::codegen::winrt::shared::imports::{
            collect_class_type_imports_by_identity, collect_used_generic_identities_from_class,
        };
        let mut imports = self.imported_type_symbols(
            collect_class_type_imports_by_identity(class),
            collect_used_generic_identities_from_class(class),
        );
        // Required views are visible either as peer imports or inline wrappers.
        imports.extend(
            class
                .required_interfaces
                .iter()
                .filter(|interface| !interface.iid.is_empty())
                .map(|interface| (interface.type_identity(), PythonSymbol::Type)),
        );
        if let Some(base) = class
            .base_class
            .as_ref()
            .filter(|base| self.is_known_ref(base))
        {
            imports.push((
                TypeIdentity::named(TypeIdentityKind::Class, &base.namespace, &base.name),
                PythonSymbol::Identity,
            ));
        }
        let owner = TypeIdentity::named(TypeIdentityKind::Class, &class.namespace, &class.name);
        let registrations = class
            .all_interfaces()
            .chain(
                class
                    .is_composable()
                    .then_some(class.overridable_interfaces.iter())
                    .into_iter()
                    .flatten(),
            )
            .map(|interface| (interface.type_identity(), PythonSymbol::Registration));
        let argument_iids = argument_iid_names(
            class
                .all_interfaces()
                .chain(class.overridable_interfaces.iter())
                .flat_map(|interface| interface.methods.iter()),
        );
        let mut context = self.with_local_types_and_iids(
            Some(owner.clone()),
            structs,
            imports,
            registrations,
            argument_iids,
            class
                .all_interfaces()
                .chain(class.overridable_interfaces.iter())
                .map(InterfaceMeta::type_identity),
        );
        context.to_mut().local_class = Some(owner);
        context
    }

    pub(super) fn for_interface_module(
        &self,
        interface: &InterfaceMeta,
        structs: &[TypeMeta],
    ) -> Cow<'_, Self> {
        let sources = super::member_plan::interface_instance_interfaces(interface);
        let generics = super::shared::collect_python_iface_generic_identities(interface);
        let imports = self.imported_type_symbols(
            super::shared::collect_python_iface_type_imports_by_identity(interface),
            generics,
        );
        let registrations = (!interface.is_delegate())
            .then(|| {
                sources
                    .iter()
                    .map(|source| (source.type_identity(), PythonSymbol::Registration))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let argument_iids =
            argument_iid_names(sources.iter().flat_map(|source| source.methods.iter()));
        let iid_owners = sources
            .iter()
            .map(|source| source.type_identity())
            .collect::<Vec<_>>();
        self.with_local_types_and_iids(
            Some(interface.type_identity()),
            structs,
            imports,
            registrations,
            argument_iids,
            iid_owners,
        )
    }

    pub(super) fn for_struct_module(&self, typ: &TypeMeta, structs: &[TypeMeta]) -> Cow<'_, Self> {
        use crate::codegen::winrt::shared::imports::{
            collect_struct_field_type_imports, collect_used_generic_identities_from_type,
        };
        self.with_local_types(
            Some(typ.type_identity()),
            structs,
            self.imported_type_symbols(
                collect_struct_field_type_imports(typ),
                collect_used_generic_identities_from_type(typ),
            ),
            [],
        )
    }

    /// Bind local declarations and imported conversion helpers in one module.
    fn with_local_types(
        &self,
        owner: Option<PythonTypeIdentity>,
        structs: &[TypeMeta],
        imports: impl IntoIterator<Item = (PythonTypeIdentity, PythonSymbol)>,
        registrations: impl IntoIterator<Item = (PythonTypeIdentity, PythonSymbol)>,
    ) -> Cow<'_, Self> {
        self.with_local_types_and_iids(owner, structs, imports, registrations, [], [])
    }

    fn with_local_types_and_iids(
        &self,
        owner: Option<PythonTypeIdentity>,
        structs: &[TypeMeta],
        imports: impl IntoIterator<Item = (PythonTypeIdentity, PythonSymbol)>,
        registrations: impl IntoIterator<Item = (PythonTypeIdentity, PythonSymbol)>,
        argument_iids: impl IntoIterator<Item = String>,
        iid_owners: impl IntoIterator<Item = PythonTypeIdentity>,
    ) -> Cow<'_, Self> {
        let declarations = owner
            .iter()
            .map(|identity| (identity.clone(), self.declaration_name(identity)))
            .chain(structs.iter().filter_map(|typ| match typ {
                TypeMeta::Struct { name, .. }
                    if !self.is_packaged()
                        && owner.as_ref().and_then(TypeIdentity::kind)
                            != Some(TypeIdentityKind::Struct) =>
                {
                    Some((typ.type_identity(), name.clone()))
                }
                _ => None,
            }));
        let mut context = Cow::Borrowed(self);
        for (identity, declaration_name) in declarations {
            let identity = self.normalize_identity(&identity);
            if self.reference_name(&identity) != declaration_name
                && self.shared.projections.contains_key(&identity)
            {
                context
                    .to_mut()
                    .local_reference_overrides
                    .insert(identity, declaration_name);
            }
        }
        let mut symbols = BTreeMap::new();
        for typ in structs {
            let identity = self.identity_for_type(typ);
            for role in STRUCT_SYMBOLS {
                if role != PythonSymbol::Type || super::native_types::foundation_type(typ).is_none()
                {
                    symbols.insert(
                        (identity.clone(), role),
                        context.symbol_reference(&identity, role),
                    );
                }
            }
        }
        for (identity, role) in imports {
            let identity = self.normalize_identity(&identity);
            if owner.as_ref() != Some(&identity) {
                symbols.insert(
                    (identity.clone(), role),
                    context.symbol_reference(&identity, role),
                );
            }
        }
        if let Some(identity) = &owner
            && identity.kind() != Some(TypeIdentityKind::Struct)
        {
            let mut roles = vec![PythonSymbol::Type];
            if identity.kind() == Some(TypeIdentityKind::Class) {
                roles.extend([PythonSymbol::Like, PythonSymbol::Identity]);
            } else if identity.kind() == Some(TypeIdentityKind::Interface) {
                roles.push(PythonSymbol::Identity);
            }
            for role in roles {
                symbols.insert(
                    (identity.clone(), role),
                    context.symbol_reference(identity, role),
                );
            }
        }
        let mut registration_identities = Vec::new();
        for (identity, role) in registrations {
            let identity = self.normalize_identity(&identity);
            if role.is_registration() {
                registration_identities.push(identity.clone());
            }
            symbols.insert(
                (identity.clone(), role),
                context.symbol_reference(&identity, role),
            );
        }
        let mut groups = BTreeMap::<String, Vec<(PythonTypeIdentity, PythonSymbol)>>::new();
        for (key, name) in &symbols {
            groups.entry(name.clone()).or_default().push(key.clone());
        }
        let mut reserved = groups.keys().cloned().collect::<HashSet<_>>();
        if groups.values().any(|group| group.len() > 1) {
            // Freeze each visible role before changing a type alias: its Like and
            // identity imports may keep their existing, independently valid names.
            context.to_mut().module_symbols.extend(symbols);
        }
        for group in groups.values().filter(|group| group.len() > 1) {
            let can_alias_helper = |identity: &TypeIdentity, role: PythonSymbol| {
                identity.kind() == Some(TypeIdentityKind::Struct)
                    && role != PythonSymbol::Type
                    && owner.as_ref() != Some(identity)
            };
            let fixed_symbol_count = group
                .iter()
                .filter(|(identity, role)| !can_alias_helper(identity, *role))
                .count();
            let fixed_type_count = group
                .iter()
                .filter(|(identity, role)| {
                    !can_alias_helper(identity, *role) && !role.is_registration()
                })
                .count();
            for (identity, role) in group {
                let rename = if role.is_registration() {
                    fixed_symbol_count > 1
                } else {
                    owner.as_ref() != Some(identity)
                        && (can_alias_helper(identity, *role) || fixed_type_count > 1)
                };
                if !rename {
                    continue;
                }
                let candidate = role.named(&semantic_qualifier(identity));
                let mut name = candidate.clone();
                let mut index = 0;
                while !reserved.insert(name.clone()) {
                    name = format!(
                        "{candidate}_{:016x}_{index}",
                        stable_module_hash(&identity.canonical_key())
                    );
                    index += 1;
                }
                context
                    .to_mut()
                    .module_symbols
                    .insert((identity.clone(), *role), name);
            }
        }
        for identity in iid_owners {
            reserved.insert(format!("IID_{}", context.reference_name(&identity)));
        }
        // Reserve all four lazy registration helper names (`_c_<Base>`,
        // `_s_<Base>`, `_get_<Base>`, `_m_<Base>`) so no custom interface name
        // (e.g., `IFoo` vs `IFooM` or `c_IFoo`) or support symbol can collide.
        let mut seen_reg_identities = HashSet::new();
        for identity in registration_identities {
            if !seen_reg_identities.insert(identity.clone()) {
                continue;
            }
            let current = context.symbol_reference(&identity, PythonSymbol::Registration);
            let helper_names = |reg_var: &str| {
                let base = reg_var.strip_prefix('_').unwrap_or(reg_var);
                [
                    format!("_c_{base}"),
                    format!("_s_{base}"),
                    format!("_get_{base}"),
                    format!("_m_{base}"),
                ]
            };
            let current_helpers = helper_names(&current);
            if current_helpers.iter().any(|h| reserved.contains(h)) {
                let candidate = PythonSymbol::Registration.named(&semantic_qualifier(&identity));
                let mut name = candidate.clone();
                let mut index = 0;
                loop {
                    let helpers = helper_names(&name);
                    if !reserved.contains(&name) && helpers.iter().all(|h| !reserved.contains(h)) {
                        reserved.insert(name.clone());
                        reserved.extend(helpers);
                        context
                            .to_mut()
                            .module_symbols
                            .insert((identity.clone(), PythonSymbol::Registration), name);
                        break;
                    }
                    name = format!(
                        "{candidate}_{:016x}_{index}",
                        stable_module_hash(&identity.canonical_key())
                    );
                    index += 1;
                }
            } else {
                reserved.extend(current_helpers);
            }
        }
        // Support imports yield to metadata declarations and their allocated roles.
        for helper in [
            PythonSupportSymbol::ObjectInput,
            PythonSupportSymbol::ObjectReturn,
            PythonSupportSymbol::ObjectInputValue,
            PythonSupportSymbol::MappingInput,
            PythonSupportSymbol::CovariantMapping,
            PythonSupportSymbol::MappingKey,
            PythonSupportSymbol::MappingDefault,
            PythonSupportSymbol::AsInterface,
            PythonSupportSymbol::InvokeIid,
            PythonSupportSymbol::UnboxObject,
            PythonSupportSymbol::ProjectObject,
            PythonSupportSymbol::ProjectClass,
            PythonSupportSymbol::WrapUnsealedValues,
            PythonSupportSymbol::BoxObjectInput,
            PythonSupportSymbol::CanBoxObject,
            PythonSupportSymbol::ReleaseTemps,
            PythonSupportSymbol::CollectionItem,
            PythonSupportSymbol::StringResult,
            PythonSupportSymbol::BoxObject,
            PythonSupportSymbol::PropertyType,
            PythonSupportSymbol::CanCast,
            PythonSupportSymbol::LegacyCall,
            PythonSupportSymbol::LegacyIntGuard,
            PythonSupportSymbol::ProjectedBase,
            PythonSupportSymbol::RuntimeClassBase,
            PythonSupportSymbol::InterfaceBase,
            PythonSupportSymbol::UnsupportedInterfaceBase,
            PythonSupportSymbol::ImplementableInterfaceBase,
            PythonSupportSymbol::ActivationFactory,
            PythonSupportSymbol::ActivateInstance,
            PythonSupportSymbol::CachedFactory,
            PythonSupportSymbol::BindMethod,
            PythonSupportSymbol::MakeSlotGetter,
            PythonSupportSymbol::MakeSharedSlotGetter,
            PythonSupportSymbol::MakeLazyGetattr,
            PythonSupportSymbol::LazyReg,
            PythonSupportSymbol::ExactWrap,
            PythonSupportSymbol::CtorError,
            PythonSupportSymbol::BoxReference,
            PythonSupportSymbol::UnboxReference,
            PythonSupportSymbol::StructReplace,
            PythonSupportSymbol::Deprecated,
        ] {
            let preferred = helper.name();
            let mut name = preferred.to_string();
            let mut index = 2;
            while !reserved.insert(name.clone()) {
                name = format!("{preferred}_{index}");
                index += 1;
            }
            if name != preferred {
                context.to_mut().module_support_symbols.insert(helper, name);
            }
        }
        for preferred in argument_iids {
            let mut name = preferred.clone();
            let mut index = 2;
            while !reserved.insert(name.clone()) {
                name = format!("{preferred}_{index}");
                index += 1;
            }
            if name != preferred {
                context
                    .to_mut()
                    .module_argument_iids
                    .insert(preferred, name);
            }
        }
        context
    }

    pub(crate) fn support_symbol_reference(&self, symbol: PythonSupportSymbol) -> &str {
        self.module_support_symbols
            .get(&symbol)
            .map_or(symbol.name(), String::as_str)
    }

    pub(crate) fn support_symbol_import(&self, symbol: PythonSupportSymbol) -> String {
        let declaration = symbol.name();
        let reference = self.support_symbol_reference(symbol);
        if declaration == reference {
            declaration.to_string()
        } else {
            format!("{declaration} as {reference}")
        }
    }

    pub(crate) fn argument_iid_reference<'a>(&'a self, preferred: &'a str) -> &'a str {
        self.module_argument_iids
            .get(preferred)
            .map_or(preferred, String::as_str)
    }

    pub(crate) fn declaration_name(&self, identity: &PythonTypeIdentity) -> String {
        if identity.kind() == Some(TypeIdentityKind::Struct) {
            legacy_projected_name(identity)
        } else {
            self.projected_name(identity)
        }
    }

    pub(crate) fn symbol_declaration(
        &self,
        identity: &PythonTypeIdentity,
        role: PythonSymbol,
    ) -> String {
        role.named(&self.declaration_name(identity))
    }

    pub(crate) fn symbol_reference(
        &self,
        identity: &PythonTypeIdentity,
        role: PythonSymbol,
    ) -> String {
        let identity = self.normalize_identity(identity);
        if let Some(symbol) = self.module_symbols.get(&(identity.clone(), role)) {
            return symbol.clone();
        }
        let name =
            if identity.kind() == Some(TypeIdentityKind::Struct) && role != PythonSymbol::Type {
                self.declaration_name(&identity)
            } else {
                self.reference_name(&identity)
            };
        role.named(&name)
    }

    pub(crate) fn symbol_import(
        &self,
        identity: &PythonTypeIdentity,
        role: PythonSymbol,
    ) -> String {
        let declaration = self.symbol_declaration(identity, role);
        let reference = self.symbol_reference(identity, role);
        if declaration == reference {
            declaration
        } else {
            format!("{declaration} as {reference}")
        }
    }

    pub(crate) fn struct_symbol(&self, typ: &TypeMeta, role: PythonSymbol) -> String {
        self.symbol_reference(&self.identity_for_type(typ), role)
    }

    pub(crate) fn registration_symbol(&self, interface: &InterfaceMeta) -> String {
        self.symbol_reference(&interface.type_identity(), PythonSymbol::Registration)
    }

    pub fn set_emit_runtime_xml_docs(&mut self, emit: bool) {
        self.emit_runtime_xml_docs = emit;
    }

    pub fn emit_runtime_xml_docs(&self) -> bool {
        self.emit_runtime_xml_docs
    }

    pub fn configure_implementation_helpers(
        &mut self,
        owners: impl IntoIterator<Item = (PythonTypeIdentity, Vec<ImplementationHelper>)>,
    ) {
        let mut ambiguous_delegate_helpers = Vec::new();
        let owners = owners
            .into_iter()
            .map(|(identity, helpers)| {
                let projected_name = self.projected_name(&identity);
                if helpers.iter().any(|helper| helper.key == "delegate-create")
                    && self.reference_name(&identity) != projected_name
                {
                    ambiguous_delegate_helpers.extend(
                        helpers
                            .iter()
                            .map(|helper| format!("{projected_name}{}", helper.suffix)),
                    );
                }
                HelperOwner {
                    identity: identity.canonical_key(),
                    projected_name,
                    qualified_name: semantic_qualifier(&identity),
                    helpers,
                }
            })
            .collect::<Vec<_>>();
        let reserved = self
            .shared
            .projections
            .iter()
            .flat_map(|(identity, projection)| {
                [
                    projection.projected_name.clone(),
                    projection.reference_name.clone(),
                    legacy_projected_name(identity),
                    format!("IID_{}", projection.projected_name),
                ]
            });
        self.implementation_helpers = Arc::new(allocate_helpers(
            owners,
            reserved.chain(ambiguous_delegate_helpers),
            false,
        ));
    }

    pub fn implementation_helpers(&self, identity: &PythonTypeIdentity) -> &[ImplementationHelper] {
        self.implementation_helpers
            .get(&self.normalize_identity(identity).canonical_key())
            .map_or(&[], Vec::as_slice)
    }

    pub fn set_raw_object_returns(&mut self, value: bool) {
        self.raw_object_returns = value;
    }

    pub fn raw_object_returns(&self) -> bool {
        self.raw_object_returns
    }

    pub fn register_unsealed_classes(&mut self, classes: &[crate::meta::ClassMeta]) {
        let mut unsealed = HashSet::new();
        for class in classes {
            if !class.is_sealed || class.is_composable() {
                unsealed.insert(TypeIdentity::named(
                    TypeIdentityKind::Class,
                    class.namespace.clone(),
                    class.name.clone(),
                ));
            }
            for ancestor in class.base_class.iter().chain(&class.ancestor_classes) {
                unsealed.insert(TypeIdentity::named(
                    TypeIdentityKind::Class,
                    ancestor.namespace.clone(),
                    ancestor.name.clone(),
                ));
            }
        }
        Arc::make_mut(&mut self.unsealed_classes).extend(unsealed);
        let unsealed_ref = &self.unsealed_classes;
        let sealed = Arc::make_mut(&mut self.sealed_default_iids);
        sealed.retain(|id, _| !unsealed_ref.contains(id));
        for class in classes {
            if !class.is_sealed
                || class.is_composable()
                || !super::has_native_projector(class)
                || super::collections::stock_json_class_contract(class).is_some()
            {
                continue;
            }
            let Some(default_iface) = class.default_interface.as_ref() else {
                continue;
            };
            if default_iface.iid.is_empty() {
                continue;
            }
            let identity = TypeIdentity::named(
                TypeIdentityKind::Class,
                class.namespace.clone(),
                class.name.clone(),
            );
            if !unsealed_ref.contains(&identity) {
                sealed.insert(identity, default_iface.iid.clone());
            }
        }
    }

    pub(crate) fn is_unsealed_class(&self, typ: &TypeMeta) -> bool {
        matches!(typ, TypeMeta::RuntimeClass { .. })
            && self.unsealed_classes.contains(&self.identity_for_type(typ))
    }

    pub(crate) fn can_use_exact_sealed_return(&self, typ: &TypeMeta) -> bool {
        let TypeMeta::RuntimeClass {
            default_interface: Some(default_interface),
            ..
        } = typ
        else {
            return false;
        };
        let TypeMeta::Interface { iid, .. } = default_interface.as_ref() else {
            return false;
        };
        if iid.is_empty() {
            return false;
        }
        let identity = self.identity_for_type(typ);
        !self.unsealed_classes.contains(&identity)
            && self
                .sealed_default_iids
                .get(&identity)
                .is_some_and(|default_iid| default_iid.eq_ignore_ascii_case(iid))
    }

    pub(crate) fn is_unsealed_class_identity(&self, identity: &PythonTypeIdentity) -> bool {
        self.unsealed_classes.contains(identity)
    }

    /// Record the `Invoke` signatures, with generic arguments substituted, of
    /// the delegates referenced by `interfaces`.
    pub fn register_delegate_invokes<'a>(
        &mut self,
        interfaces: impl IntoIterator<Item = &'a InterfaceMeta>,
    ) {
        let entries = interfaces
            .into_iter()
            .flat_map(|interface| &interface.implementation_metadata.delegates)
            .map(|delegate| (self.identity_for_type(&delegate.typ), &delegate.invoke))
            .collect::<Vec<_>>();
        let invokes = Arc::make_mut(&mut self.delegate_invokes);
        for (identity, invoke) in entries {
            invokes.entry(identity).or_insert_with(|| invoke.clone());
        }
    }

    /// Record which delegates in `interfaces` have a complete, supported
    /// callable projection (`NameFromValue` / `NameCallable`).
    pub fn register_callable_delegates<'a>(
        &mut self,
        interfaces: impl IntoIterator<Item = &'a InterfaceMeta>,
    ) {
        let supported = interfaces
            .into_iter()
            .filter(|iface| iface.is_delegate())
            .filter_map(|iface| {
                let mut projected = iface.clone();
                projected.name = self.projected_name_for_interface(iface);
                super::implementation::project_delegate(self, &projected)
                    .supported
                    .then(|| self.normalize_identity(&iface.type_identity()))
            })
            .collect::<Vec<_>>();
        let callable = Arc::make_mut(&mut self.callable_delegates);
        callable.extend(supported);
    }

    /// Record callable delegate identities explicitly (for synthetic unit tests
    /// that do not supply standalone delegate `InterfaceMeta` definitions).
    pub fn register_callable_delegate_identities(
        &mut self,
        identities: impl IntoIterator<Item = PythonTypeIdentity>,
    ) {
        let normalized = identities
            .into_iter()
            .map(|identity| self.normalize_identity(&identity))
            .collect::<Vec<_>>();
        Arc::make_mut(&mut self.callable_delegates).extend(normalized);
    }

    /// The `Invoke` signature of a registered delegate type.
    pub(crate) fn delegate_invoke(&self, typ: &TypeMeta) -> Option<&MethodMeta> {
        self.delegate_invokes.get(&self.identity_for_type(typ))
    }

    pub(crate) fn is_known_delegate(&self, typ: &TypeMeta) -> bool {
        self.is_delegate_type(typ) && self.is_known_type(typ)
    }

    pub(crate) fn is_callable_delegate_identity(&self, identity: &PythonTypeIdentity) -> bool {
        let identity = self.normalize_identity(identity);
        self.contains_identity(&identity) && self.callable_delegates.contains(&identity)
    }

    pub(crate) fn is_callable_delegate(&self, typ: &TypeMeta) -> bool {
        self.is_delegate_type(typ)
            && self.is_callable_delegate_identity(&self.identity_for_type(typ))
    }

    pub(crate) fn delegate_helper_name(&self, typ: &TypeMeta, key: &str, suffix: &str) -> String {
        let identity = self.identity_for_type(typ);
        self.delegate_helper_for_identity(&identity, key, suffix)
    }

    pub(crate) fn delegate_has_outputs(&self, identity: &PythonTypeIdentity) -> bool {
        self.delegate_invokes
            .get(identity)
            .is_some_and(MethodMeta::has_outputs)
    }

    pub(crate) fn delegate_helper_for_identity(
        &self,
        identity: &PythonTypeIdentity,
        key: &str,
        suffix: &str,
    ) -> String {
        self.implementation_helpers(identity)
            .iter()
            .find(|helper| helper.key == key)
            .map_or_else(
                || format!("{}{suffix}", self.projected_name(identity)),
                |helper| helper.name.clone(),
            )
    }

    pub(crate) fn implementation_helper_name(
        &self,
        interface: &InterfaceMeta,
        key: &str,
        suffix: &str,
    ) -> String {
        let identity = self
            .shared
            .by_ns_and_projected_name
            .get(&(interface.namespace.clone(), interface.name.clone()))
            .cloned()
            .unwrap_or_else(|| interface.type_identity());
        if let Some(helper) = self
            .implementation_helpers(&identity)
            .iter()
            .find(|helper| helper.key == key)
        {
            return helper.name.clone();
        }
        let helpers = allocate_single_owner_helpers(
            HelperOwner {
                identity: identity.canonical_key(),
                projected_name: interface.name.clone(),
                qualified_name: semantic_qualifier(&identity),
                helpers: interface_helpers(interface, true),
            },
            &self.shared.projected_name_set,
            std::iter::empty(),
            false,
        );
        helpers
            .into_iter()
            .find(|helper| helper.key == key)
            .map_or_else(
                || format!("{}{suffix}", interface.name),
                |helper| helper.name,
            )
    }

    pub fn normalize_identity(&self, identity: &PythonTypeIdentity) -> PythonTypeIdentity {
        let identity = match identity {
            TypeIdentity::ClosedGeneric {
                kind,
                namespace,
                name,
                arguments,
            } => TypeIdentity::closed_generic(
                *kind,
                namespace.clone(),
                name.clone(),
                arguments
                    .iter()
                    .map(|argument| self.normalize_identity(argument)),
            ),
            TypeIdentity::Array { element } => TypeIdentity::Array {
                element: Box::new(self.normalize_identity(element)),
            },
            TypeIdentity::AsyncActionWithProgress { progress } => {
                TypeIdentity::AsyncActionWithProgress {
                    progress: Box::new(self.normalize_identity(progress)),
                }
            }
            TypeIdentity::AsyncOperation { result } => TypeIdentity::AsyncOperation {
                result: Box::new(self.normalize_identity(result)),
            },
            TypeIdentity::AsyncOperationWithProgress { result, progress } => {
                TypeIdentity::AsyncOperationWithProgress {
                    result: Box::new(self.normalize_identity(result)),
                    progress: Box::new(self.normalize_identity(progress)),
                }
            }
            _ => identity.clone(),
        };
        self.shared
            .aliases
            .get(&identity)
            .cloned()
            .unwrap_or(identity)
    }

    pub fn identity_for_type(&self, typ: &TypeMeta) -> PythonTypeIdentity {
        self.normalize_identity(&typ.type_identity())
    }

    pub fn contains_identity(&self, identity: &PythonTypeIdentity) -> bool {
        self.shared
            .projections
            .contains_key(&self.normalize_identity(identity))
    }

    pub fn is_known_type(&self, typ: &TypeMeta) -> bool {
        self.contains_identity(&typ.type_identity())
    }

    pub fn has_named_type(&self, namespace: &str, name: &str) -> bool {
        self.shared
            .known_named_types
            .contains(&(namespace.to_string(), name.to_string()))
    }

    pub fn known_full_names(&self) -> HashSet<String> {
        self.shared
            .projections
            .keys()
            .filter_map(|identity| {
                Some(format!(
                    "{}.{}",
                    identity.namespace()?,
                    identity.definition_name()?
                ))
            })
            .collect()
    }

    pub fn is_known_ref(&self, reference: &TypeRef) -> bool {
        let kind = match reference.kind {
            TypeKind::Class => TypeIdentityKind::Class,
            TypeKind::Enum => TypeIdentityKind::Enum,
            TypeKind::Interface => TypeIdentityKind::Interface,
        };
        self.contains_identity(&TypeIdentity::named(
            kind,
            reference.namespace.clone(),
            reference.name.clone(),
        ))
    }

    pub fn is_delegate_type(&self, typ: &TypeMeta) -> bool {
        self.identity_for_type(typ).kind() == Some(TypeIdentityKind::Delegate)
    }

    pub fn projected_name(&self, identity: &PythonTypeIdentity) -> String {
        let identity = self.normalize_identity(identity);
        self.shared
            .projections
            .get(&identity)
            .map(|projection| projection.projected_name.clone())
            .unwrap_or_else(|| legacy_projected_name(&identity))
    }

    pub fn compatibility_name(&self, identity: &PythonTypeIdentity) -> String {
        legacy_projected_name(&self.normalize_identity(identity))
    }

    pub fn projected_name_for_type(&self, typ: &TypeMeta) -> String {
        self.projected_name(&self.identity_for_type(typ))
    }

    pub fn projected_name_for_interface(&self, interface: &InterfaceMeta) -> String {
        self.projected_name(&interface.type_identity())
    }

    pub(crate) fn class_name(&self, class: &crate::meta::ClassMeta) -> String {
        self.projected_name(&TypeIdentity::named(
            TypeIdentityKind::Class,
            &class.namespace,
            &class.name,
        ))
    }

    pub fn reference_name(&self, identity: &PythonTypeIdentity) -> String {
        let identity = self.normalize_identity(identity);
        if let Some(name) = self
            .module_symbols
            .get(&(identity.clone(), PythonSymbol::Type))
        {
            return name.clone();
        }
        self.unaliased_reference_name(&identity)
    }

    fn unaliased_reference_name(&self, identity: &PythonTypeIdentity) -> String {
        if let Some(override_name) = self.local_reference_overrides.get(identity) {
            return override_name.clone();
        }
        self.shared
            .projections
            .get(identity)
            .map(|projection| projection.reference_name.clone())
            .unwrap_or_else(|| self.projected_name(identity))
    }

    pub fn reference_name_for_type(&self, typ: &TypeMeta) -> String {
        self.reference_name(&self.identity_for_type(typ))
    }

    pub fn implementation_module(&self, identity: &PythonTypeIdentity) -> String {
        let identity = self.normalize_identity(identity);
        self.shared
            .projections
            .get(&identity)
            .map(|projection| projection.implementation_module.clone())
            .unwrap_or_else(|| {
                let projected_name = legacy_projected_name(&identity);
                if self.packaged
                    || matches!(
                        identity,
                        TypeIdentity::Named {
                            kind: TypeIdentityKind::Class
                                | TypeIdentityKind::Enum
                                | TypeIdentityKind::Interface
                                | TypeIdentityKind::Struct,
                            ..
                        }
                    )
                {
                    qualified_module_name(
                        &identity,
                        identity.namespace().unwrap_or_default(),
                        &projected_name,
                    )
                } else {
                    unqualified_module_name(&identity, &projected_name)
                }
            })
    }

    pub fn implementation_module_for_type(&self, typ: &TypeMeta) -> String {
        self.implementation_module(&self.identity_for_type(typ))
    }

    pub fn implementation_module_for_named(
        &self,
        kind: TypeIdentityKind,
        namespace: &str,
        name: &str,
    ) -> String {
        self.implementation_module(&TypeIdentity::named(kind, namespace, name))
    }

    pub fn implementation_module_for_interface(&self, interface: &InterfaceMeta) -> String {
        self.implementation_module(&interface.type_identity())
    }

    pub fn public_qualified_module(&self, identity: &PythonTypeIdentity) -> String {
        let identity = self.normalize_identity(identity);
        let mut segments = python_namespace_segments(identity.namespace().unwrap_or_default());
        let module = self
            .shared
            .projections
            .get(&identity)
            .map(|projection| projection.public_module.clone())
            .unwrap_or_else(|| public_module_name(&identity, &legacy_projected_name(&identity)));
        segments.push(module);
        segments.join(".")
    }

    pub fn public_module(&self, identity: &PythonTypeIdentity) -> String {
        self.public_qualified_module(identity)
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_string()
    }

    pub fn public_qualified_module_for_export(
        &self,
        identity: &PythonTypeIdentity,
        projected_name: &str,
    ) -> String {
        let identity = self.normalize_identity(identity);
        let mut segments = python_namespace_segments(identity.namespace().unwrap_or_default());
        segments.push(public_module_name(&identity, projected_name));
        segments.join(".")
    }

    pub fn root_name_is_unambiguous(&self, identity: &PythonTypeIdentity) -> bool {
        self.shared
            .compatibility_counts
            .get(&legacy_projected_name(identity))
            .copied()
            .unwrap_or_default()
            == 1
    }
}

pub fn python_namespace_segments(namespace: &str) -> Vec<String> {
    namespace
        .split('.')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            let name = to_snake_case(segment);
            shorten_module_component_with_hash_input(
                &name,
                &name,
                MAX_PYTHON_NAMESPACE_COMPONENT_LENGTH,
            )
        })
        .collect()
}

pub fn python_public_module_name(name: &str) -> String {
    shorten_module_component(&to_snake_case(name))
}

pub fn python_public_qualified_module_name(namespace: &str, name: &str) -> String {
    let mut segments = python_namespace_segments(namespace);
    segments.push(public_module_name_with_hash_input(
        namespace,
        name,
        &format!("{namespace}.{name}"),
    ));
    segments.join(".")
}

fn is_winrt_uint_suffix(token: &str) -> bool {
    matches!(token, "int8" | "int16" | "int32" | "int64")
}

fn collapse_winrt_uint_tokens(name: &str) -> String {
    let tokens: Vec<_> = name.split('_').collect();
    let mut normalized = Vec::with_capacity(tokens.len());
    let mut index = 0;
    while index < tokens.len() {
        if tokens[index] == "u"
            && index + 1 < tokens.len()
            && is_winrt_uint_suffix(tokens[index + 1])
        {
            normalized.push(format!("u{}", tokens[index + 1]));
            index += 2;
        } else {
            normalized.push(tokens[index].to_string());
            index += 1;
        }
    }
    normalized.join("_")
}

/// Convert PascalCase / camelCase to snake_case.
pub(crate) fn to_snake_case(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let mut result = String::new();
    let chars: Vec<char> = s.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                let prev_lower_or_digit =
                    chars[i - 1].is_lowercase() || chars[i - 1].is_ascii_digit();
                let next_lower = i + 1 < chars.len() && chars[i + 1].is_lowercase();
                if prev_lower_or_digit || (next_lower && chars[i - 1].is_uppercase()) {
                    result.push('_');
                }
            }
            result.push(c.to_lowercase().next().unwrap());
        } else {
            result.push(c);
        }
    }
    let result = collapse_winrt_uint_tokens(result.trim_start_matches('_'));
    if is_py_reserved(&result) {
        format!("{}_", result)
    } else {
        result
    }
}

pub(crate) fn is_py_reserved(s: &str) -> bool {
    matches!(
        s,
        "False"
            | "True"
            | "None"
            | "and"
            | "as"
            | "assert"
            | "async"
            | "await"
            | "break"
            | "class"
            | "continue"
            | "def"
            | "del"
            | "elif"
            | "else"
            | "except"
            | "finally"
            | "for"
            | "from"
            | "global"
            | "if"
            | "import"
            | "in"
            | "is"
            | "lambda"
            | "nonlocal"
            | "not"
            | "or"
            | "pass"
            | "raise"
            | "return"
            | "try"
            | "while"
            | "with"
            | "yield"
    )
}

/// Convert a PascalCase name to a snake_case Python filename (without extension).
pub fn to_snake_case_filename(name: &str) -> String {
    shorten_module_component(&to_snake_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_support_helper_yields_to_visible_roles(helper: PythonSupportSymbol) {
        let name = helper.name();
        let [second, third] = [format!("{name}_2"), format!("{name}_3")];
        let others = [
            PythonSupportSymbol::ObjectInput,
            PythonSupportSymbol::MappingInput,
            PythonSupportSymbol::CovariantMapping,
            PythonSupportSymbol::MappingKey,
            PythonSupportSymbol::MappingDefault,
            PythonSupportSymbol::AsInterface,
            PythonSupportSymbol::CollectionItem,
            PythonSupportSymbol::StringResult,
            PythonSupportSymbol::BoxObject,
            PythonSupportSymbol::PropertyType,
            PythonSupportSymbol::CanCast,
            PythonSupportSymbol::LegacyCall,
            PythonSupportSymbol::LegacyIntGuard,
        ]
        .into_iter()
        .filter(|other| *other != helper)
        .collect::<Vec<_>>();
        for kind in [
            TypeIdentityKind::Class,
            TypeIdentityKind::Interface,
            TypeIdentityKind::Struct,
        ] {
            for packaged in [false, true] {
                let owner = TypeIdentity::named(kind, "Audit", name);
                let peer = TypeIdentity::named(TypeIdentityKind::Enum, "Audit", &second);
                let unused = TypeIdentity::named(TypeIdentityKind::Enum, "Unused", &third);
                let context =
                    PythonProjectionContext::new([owner.clone(), peer.clone(), unused], packaged)
                        .unwrap();
                let structs = if kind == TypeIdentityKind::Struct {
                    vec![TypeMeta::Struct {
                        namespace: "Audit".into(),
                        name: name.into(),
                        fields: vec![],
                    }]
                } else {
                    vec![]
                };
                let module = context.with_local_types(
                    Some(owner.clone()),
                    &structs,
                    [(peer.clone(), PythonSymbol::Type)],
                    [],
                );
                assert_eq!(module.reference_name(&owner), name);
                assert_eq!(module.reference_name(&peer), second);
                assert_eq!(module.support_symbol_reference(helper), third);
                assert_eq!(
                    module.support_symbol_import(helper),
                    format!("{name} as {third}")
                );
                for other in &others {
                    assert_eq!(module.support_symbol_import(*other), other.name());
                }
                let isolated = context.with_local_types(Some(owner), &structs, [], []);
                assert_eq!(isolated.support_symbol_reference(helper), second);
                let control = context.with_local_types(Some(peer), &[], [], []);
                assert_eq!(control.support_symbol_import(helper), name);
                assert_eq!(context.support_symbol_import(helper), name);
            }
        }
    }

    #[test]
    fn object_input_helper_yields_to_visible_roles_without_renaming_metadata() {
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::ObjectInput);
    }

    #[test]
    fn mapping_input_helper_yields_to_visible_roles_without_renaming_metadata() {
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::MappingInput);
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::CovariantMapping);
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::MappingKey);
    }

    #[test]
    fn as_interface_helper_yields_to_visible_roles_without_renaming_metadata() {
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::AsInterface);
    }

    #[test]
    fn collection_item_helper_yields_to_visible_roles_without_renaming_metadata() {
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::CollectionItem);
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::StringResult);
    }

    #[test]
    fn resource_key_helpers_yield_to_visible_roles() {
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::BoxObject);
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::PropertyType);
        assert_support_helper_yields_to_visible_roles(PythonSupportSymbol::MappingDefault);
    }

    #[test]
    fn overload_helpers_yield_to_visible_roles_without_renaming_metadata() {
        for helper in [
            PythonSupportSymbol::CanCast,
            PythonSupportSymbol::LegacyCall,
            PythonSupportSymbol::LegacyIntGuard,
            PythonSupportSymbol::ProjectedBase,
            PythonSupportSymbol::RuntimeClassBase,
            PythonSupportSymbol::InterfaceBase,
            PythonSupportSymbol::UnsupportedInterfaceBase,
            PythonSupportSymbol::ImplementableInterfaceBase,
            PythonSupportSymbol::ActivationFactory,
            PythonSupportSymbol::CtorError,
            PythonSupportSymbol::BoxReference,
            PythonSupportSymbol::UnboxReference,
            PythonSupportSymbol::StructReplace,
            PythonSupportSymbol::Deprecated,
        ] {
            assert_support_helper_yields_to_visible_roles(helper);
        }
    }

    #[test]
    fn argument_iid_constants_yield_to_metadata_declarations_and_imports() {
        let preferred = "IID_ARG_Audit_IFoo";
        let owner = TypeIdentity::named(TypeIdentityKind::Class, "Audit", preferred);
        let peer = TypeIdentity::named(TypeIdentityKind::Enum, "Audit", format!("{preferred}_2"));
        let context = PythonProjectionContext::packaged([owner.clone(), peer.clone()]).unwrap();
        let module = context.with_local_types_and_iids(
            Some(owner.clone()),
            &[],
            [(peer.clone(), PythonSymbol::Type)],
            [],
            [preferred.to_string()],
            [],
        );
        assert_eq!(module.reference_name(&owner), preferred);
        assert_eq!(module.reference_name(&peer), format!("{preferred}_2"));
        assert_eq!(
            module.argument_iid_reference(preferred),
            format!("{preferred}_3")
        );
        assert_eq!(context.argument_iid_reference(preferred), preferred);
    }

    #[test]
    fn companion_aliases_freeze_roles_and_use_only_visible_symbols() {
        let owner = TypeIdentity::named(TypeIdentityKind::Class, "Audit", "Widget");
        let peer = TypeIdentity::named(TypeIdentityKind::Class, "Audit", "WidgetLike");
        let occupied =
            TypeIdentity::named(TypeIdentityKind::Enum, "Other", "Audit_WidgetLike_class");
        let identities = [owner.clone(), peer.clone(), occupied.clone()];
        let imports = [
            (peer.clone(), PythonSymbol::Type),
            (peer.clone(), PythonSymbol::Like),
            (occupied.clone(), PythonSymbol::Type),
        ];
        for packaged in [false, true] {
            let context = PythonProjectionContext::new(identities.clone(), packaged).unwrap();
            let module = context.with_local_types(Some(owner.clone()), &[], imports.clone(), []);
            for role in [
                PythonSymbol::Type,
                PythonSymbol::Like,
                PythonSymbol::Identity,
            ] {
                assert_eq!(
                    module.symbol_reference(&owner, role),
                    context.symbol_declaration(&owner, role)
                );
            }
            let alias = module.reference_name(&peer);
            assert!(alias.starts_with("Audit_WidgetLike_class_"), "{alias}");
            assert_eq!(
                module.symbol_reference(&peer, PythonSymbol::Like),
                "WidgetLikeLike"
            );
            assert_eq!(module.reference_name(&occupied), "Audit_WidgetLike_class");
            let reversed =
                PythonProjectionContext::new(identities.clone().into_iter().rev(), packaged)
                    .unwrap();
            assert_eq!(
                module.module_symbols,
                reversed
                    .with_local_types(
                        Some(owner.clone()),
                        &[],
                        imports.clone().into_iter().rev(),
                        []
                    )
                    .module_symbols
            );
            let unused = context.with_local_types(Some(owner.clone()), &[], [], []);
            assert!(unused.module_symbols.is_empty());
            let no_fallback = context.with_local_types(
                Some(owner.clone()),
                &[],
                imports[..2].iter().cloned(),
                [],
            );
            assert_eq!(no_fallback.reference_name(&peer), "Audit_WidgetLike_class");

            let imported_like = context.with_local_types(
                Some(peer.clone()),
                &[],
                [
                    (owner.clone(), PythonSymbol::Type),
                    (owner.clone(), PythonSymbol::Like),
                ],
                [],
            );
            assert_eq!(imported_like.reference_name(&owner), "Widget");
            assert_eq!(
                imported_like.symbol_reference(&owner, PythonSymbol::Like),
                "Audit_Widget_classLike"
            );
        }
    }

    #[test]
    fn interface_identity_declarations_and_foreign_identity_imports_are_reserved() {
        let owner = TypeIdentity::named(TypeIdentityKind::Interface, "Audit", "IUse");
        let peer = TypeIdentity::named(TypeIdentityKind::Class, "Audit", "_IUseIdentity");
        let base = TypeIdentity::named(TypeIdentityKind::Class, "Audit", "Base");
        let foreign = TypeIdentity::named(TypeIdentityKind::Enum, "Audit", "_BaseIdentity");
        let context = PythonProjectionContext::packaged([
            owner.clone(),
            peer.clone(),
            base.clone(),
            foreign.clone(),
        ])
        .unwrap();
        let module = context.with_local_types(
            Some(owner.clone()),
            &[],
            [
                (peer.clone(), PythonSymbol::Type),
                (peer.clone(), PythonSymbol::Like),
                (base.clone(), PythonSymbol::Identity),
                (foreign.clone(), PythonSymbol::Type),
            ],
            [],
        );
        assert_eq!(
            module.symbol_reference(&owner, PythonSymbol::Identity),
            "_IUseIdentity"
        );
        assert_ne!(module.reference_name(&peer), "_IUseIdentity");
        assert_eq!(
            module.symbol_reference(&peer, PythonSymbol::Like),
            "_IUseIdentityLike"
        );
        assert_eq!(
            module.symbol_import(&base, PythonSymbol::Identity),
            "_BaseIdentity as _Audit_Base_classIdentity"
        );
        assert_ne!(module.reference_name(&foreign), "_BaseIdentity");
    }

    #[test]
    fn module_helper_aliases_preserve_isolated_exports_and_input_order() {
        let alpha = TypeMeta::Struct {
            namespace: "Alpha".into(),
            name: "URLValue".into(),
            fields: vec![],
        };
        let beta = TypeMeta::Struct {
            namespace: "Beta".into(),
            name: "UrlValue".into(),
            fields: vec![],
        };
        let context =
            PythonProjectionContext::packaged([alpha.type_identity(), beta.type_identity()])
                .unwrap();
        let forward = context
            .with_local_types(None, &[alpha.clone(), beta.clone()], [], [])
            .into_owned();
        let reverse = context
            .with_local_types(None, &[beta.clone(), alpha.clone()], [], [])
            .into_owned();
        for role in [
            PythonSymbol::Pack,
            PythonSymbol::Unpack,
            PythonSymbol::PrivatePack,
            PythonSymbol::PrivateUnpack,
        ] {
            assert_ne!(
                forward.struct_symbol(&alpha, role),
                forward.struct_symbol(&beta, role)
            );
            for typ in [&alpha, &beta] {
                assert_eq!(
                    forward.struct_symbol(typ, role),
                    reverse.struct_symbol(typ, role)
                );
                assert_eq!(
                    forward.symbol_import(&typ.type_identity(), role),
                    format!(
                        "{} as {}",
                        context.symbol_declaration(&typ.type_identity(), role),
                        forward.struct_symbol(typ, role),
                    )
                );
            }
        }
        assert_eq!(
            context.struct_symbol(&alpha, PythonSymbol::Pack),
            "pack_url_value"
        );
        assert_eq!(
            context.struct_symbol(&beta, PythonSymbol::Pack),
            "pack_url_value"
        );
        let owned = context
            .with_local_types(
                Some(alpha.type_identity()),
                &[alpha.clone(), beta.clone()],
                [],
                [],
            )
            .into_owned();
        assert_eq!(
            owned.struct_symbol(&alpha, PythonSymbol::Pack),
            "pack_url_value"
        );
        assert_ne!(
            owned.struct_symbol(&beta, PythonSymbol::Pack),
            "pack_url_value"
        );
    }

    #[test]
    fn cross_role_aliases_use_visible_imports_and_preserve_owned_struct_exports() {
        let typ = TypeMeta::Struct {
            namespace: "Alpha".into(),
            name: "URLValue".into(),
            fields: vec![],
        };
        let class = TypeIdentity::named(TypeIdentityKind::Class, "Kinds", "pack_url_value");
        let enum_type = TypeIdentity::named(TypeIdentityKind::Enum, "Kinds", "URLValue_TYPE");
        let context = PythonProjectionContext::packaged([
            typ.type_identity(),
            class.clone(),
            enum_type.clone(),
        ])
        .unwrap();
        let structs = std::slice::from_ref(&typ);
        let unrelated = context.with_local_types(None, structs, [], []);
        assert_eq!(
            unrelated.struct_symbol(&typ, PythonSymbol::Pack),
            "pack_url_value"
        );
        assert_eq!(
            unrelated.struct_symbol(&typ, PythonSymbol::TypeConstant),
            "URLValue_TYPE"
        );
        let imports = [
            (class.clone(), PythonSymbol::Type),
            (class.clone(), PythonSymbol::Like),
            (enum_type.clone(), PythonSymbol::Type),
        ];
        let consumer = context.with_local_types(None, structs, imports.clone(), []);
        assert_ne!(
            consumer.struct_symbol(&typ, PythonSymbol::Pack),
            "pack_url_value"
        );
        assert_ne!(
            consumer.struct_symbol(&typ, PythonSymbol::TypeConstant),
            "URLValue_TYPE"
        );
        assert_eq!(consumer.reference_name(&class), "pack_url_value");
        assert_eq!(consumer.reference_name(&enum_type), "URLValue_TYPE");

        let owned = context.with_local_types(Some(typ.type_identity()), structs, imports, []);
        assert_eq!(
            owned.struct_symbol(&typ, PythonSymbol::Pack),
            "pack_url_value"
        );
        assert_eq!(
            owned.struct_symbol(&typ, PythonSymbol::TypeConstant),
            "URLValue_TYPE"
        );
        assert_ne!(owned.reference_name(&class), "pack_url_value");
        assert_ne!(owned.reference_name(&enum_type), "URLValue_TYPE");
        assert_eq!(
            owned.symbol_reference(&class, PythonSymbol::Like),
            "pack_url_valueLike",
        );
        assert_eq!(
            owned.symbol_import(&class, PythonSymbol::Type),
            format!("pack_url_value as {}", owned.reference_name(&class)),
        );
    }

    #[test]
    fn registration_aliases_keep_independent_type_names() {
        let interface = InterfaceMeta {
            namespace: "Audit".into(),
            name: "IApplicationStatics".into(),
            ..Default::default()
        };
        let typ = TypeMeta::Struct {
            namespace: "Alpha".into(),
            name: "_IApplicationStatics".into(),
            fields: vec![],
        };
        let context =
            PythonProjectionContext::standalone([interface.type_identity(), typ.type_identity()])
                .unwrap();
        let module = context.for_interface_module(&interface, std::slice::from_ref(&typ));
        let registration = module.registration_symbol(&interface);
        assert_ne!(registration, "_IApplicationStatics");
        assert_eq!(module.reference_name_for_type(&typ), "_IApplicationStatics");
    }

    #[test]
    fn activation_registration_is_reserved_only_for_default_activation() {
        let mut class = crate::meta::ClassMeta {
            namespace: "Audit".into(),
            name: "Wrapper".into(),
            full_name: "Audit.Wrapper".into(),
            ..Default::default()
        };
        let typ = TypeMeta::Struct {
            namespace: "Alpha".into(),
            name: "_IActivationFactory".into(),
            fields: vec![],
        };
        let context = PythonProjectionContext::standalone([
            TypeIdentity::named(TypeIdentityKind::Class, &class.namespace, &class.name),
            typ.type_identity(),
        ])
        .unwrap();
        let structs = std::slice::from_ref(&typ);
        let inactive = context.for_class_module(&class, structs);
        assert_eq!(
            inactive.reference_name_for_type(&typ),
            "_IActivationFactory"
        );
        assert!(
            !inactive
                .module_symbols
                .keys()
                .any(|(_, role)| role.is_registration())
        );

        class.constructors.push(crate::meta::ConstructorMeta {
            kind: crate::meta::ConstructorKind::DefaultActivation,
            factory_interface: None,
        });
        let active = context.for_class_module(&class, structs);
        // Activation factory registration lives in _runtime.py, so a metadata
        // type named _IActivationFactory keeps its name without collision.
        assert_eq!(active.reference_name_for_type(&typ), "_IActivationFactory");
        assert_eq!(
            active.support_symbol_reference(PythonSupportSymbol::ActivationFactory),
            "_dynwinrt_activation_factory"
        );
    }

    #[test]
    fn snake_case_keeps_winrt_uint_tokens_together() {
        assert_eq!(to_snake_case("UInt8"), "uint8");
        assert_eq!(to_snake_case("UInt16"), "uint16");
        assert_eq!(to_snake_case("UInt32"), "uint32");
        assert_eq!(to_snake_case("UInt64"), "uint64");
        assert_eq!(to_snake_case("CreateUInt8"), "create_uint8");
        assert_eq!(to_snake_case("CreateUInt32Value"), "create_uint32_value");
        assert_eq!(to_snake_case("IReference_UInt32"), "i_reference_uint32");
        assert_eq!(
            to_snake_case_filename("IReference_UInt32"),
            "i_reference_uint32"
        );
    }

    #[test]
    fn public_qualified_module_uses_namespace_facades() {
        assert_eq!(
            python_public_qualified_module_name("Microsoft.UI.Xaml.Controls", "Button"),
            "microsoft.ui.xaml.controls.button"
        );
    }

    #[test]
    fn long_module_names_use_stable_hash_suffixes() {
        let name = "TypedEventHandler_MediaPlaybackCommandManager_MediaPlaybackCommandManagerAutoRepeatModeReceivedEventArgsAdditionalCompatibilitySuffix";
        let other = format!("{name}2");
        let shortened = python_public_module_name(name);
        assert_eq!(shortened.encode_utf16().count(), PYTHON_MODULE_PATH_BUDGET);
        assert_eq!(shortened, python_public_module_name(name));
        assert_ne!(shortened, python_public_module_name(&other));
        assert!(shortened.starts_with("typed_event_handler_media_playback"));
    }

    #[test]
    fn projection_context_shortens_implementation_and_public_modules_consistently() {
        let name = "TypedEventHandler_MediaPlaybackCommandManager_MediaPlaybackCommandManagerAutoRepeatModeReceivedEventArgsAdditionalCompatibilitySuffix";
        let identity = TypeIdentity::named(TypeIdentityKind::Delegate, "Windows.Foundation", name);
        let context = PythonProjectionContext::packaged([identity.clone()]).unwrap();
        let implementation = context.implementation_module(&identity);
        assert!(implementation.encode_utf16().count() <= PYTHON_MODULE_PATH_BUDGET);
        assert_eq!(implementation, context.implementation_module(&identity));
        assert!(
            context
                .public_qualified_module(&identity)
                .encode_utf16()
                .count()
                <= PYTHON_MODULE_PATH_BUDGET
        );
        assert_eq!(
            context.public_module(&identity).rsplit('_').next(),
            implementation.rsplit('_').next(),
        );
    }

    #[test]
    fn background_event_delegate_facade_uses_the_qualified_module_budget() {
        let identity = TypeIdentity::closed_generic(
            TypeIdentityKind::Delegate,
            "Windows.Foundation",
            "TypedEventHandler",
            [
                TypeIdentity::named(
                    TypeIdentityKind::Class,
                    "Windows.ApplicationModel.Background",
                    "BackgroundTaskRegistrationGroup",
                ),
                TypeIdentity::named(
                    TypeIdentityKind::Class,
                    "Windows.ApplicationModel.Activation",
                    "BackgroundActivatedEventArgs",
                ),
            ],
        );
        let context = PythonProjectionContext::packaged_with_ambiguities(
            [identity.clone()],
            ["BackgroundActivatedEventArgs".to_string()],
        )
        .unwrap();
        let implementation = context.implementation_module(&identity);
        let public = context.public_module(&identity);
        assert_eq!(public.rsplit('_').next(), implementation.rsplit('_').next(),);
        assert!(
            context
                .public_qualified_module(&identity)
                .encode_utf16()
                .count()
                <= PYTHON_MODULE_PATH_BUDGET
        );
        assert!(public.starts_with("typed_event_handler"));
        assert_eq!(public, context.public_module(&identity));
        assert_ne!(
            public,
            context.public_module(&TypeIdentity::closed_generic(
                TypeIdentityKind::Delegate,
                "Windows.Foundation",
                "TypedEventHandler",
                [
                    TypeIdentity::Primitive {
                        name: "Object".into()
                    },
                    TypeIdentity::Primitive {
                        name: "Object".into()
                    }
                ],
            ))
        );
    }

    #[test]
    fn module_budgets_count_utf16_without_splitting_characters() {
        let unicode = "\u{10428}".repeat(40);
        assert_eq!(unicode.chars().count(), 40);
        assert_eq!(unicode.encode_utf16().count(), 80);
        let shortened = python_public_module_name(&unicode);
        assert!(shortened.encode_utf16().count() <= PYTHON_MODULE_PATH_BUDGET);
        assert!(shortened.starts_with("\u{10428}"));
        assert!(shortened.ends_with(&format!("{:016x}", stable_module_hash(&unicode))));

        let namespace = "\u{10428}".repeat(70);
        let segments = python_namespace_segments(&namespace);
        assert_eq!(segments.len(), 1);
        assert!(segments[0].encode_utf16().count() <= MAX_PYTHON_NAMESPACE_COMPONENT_LENGTH);
    }

    #[test]
    fn module_budget_reserves_the_complete_atomic_bytecode_path() {
        let site_packages = format!(r"C:\{}", "x".repeat(127));
        let package = "p".repeat(16);
        let module = "m".repeat(PYTHON_MODULE_PATH_BUDGET);
        let temporary = format!(
            r"{site_packages}\{package}\__pycache__\{module}.cpython-314.opt-2.pyc.{}",
            u64::MAX,
        );
        assert_eq!(site_packages.encode_utf16().count(), 130);
        assert_eq!(temporary.encode_utf16().count(), 259);
    }

    #[test]
    fn only_over_budget_modules_change_and_public_paths_include_namespaces() {
        let short = TypeIdentity::named(TypeIdentityKind::Class, "Windows.Foundation", "Uri");
        let long = TypeIdentity::named(
            TypeIdentityKind::Interface,
            "Windows.Foundation.Collections",
            "I".repeat(PYTHON_MODULE_PATH_BUDGET),
        );
        let context = PythonProjectionContext::packaged([short.clone(), long.clone()]).unwrap();
        assert_eq!(
            context.implementation_module(&short),
            "windows__foundation__uri"
        );
        assert_eq!(
            context.public_qualified_module(&short),
            "windows.foundation.uri"
        );
        assert_eq!(
            context.projected_name(&long),
            "I".repeat(PYTHON_MODULE_PATH_BUDGET)
        );
        for module in [
            context.implementation_module(&long),
            context.public_qualified_module(&long),
        ] {
            assert!(module.encode_utf16().count() <= PYTHON_MODULE_PATH_BUDGET);
        }
        assert_eq!(
            python_public_module_name(&"x".repeat(PYTHON_MODULE_PATH_BUDGET)),
            "x".repeat(PYTHON_MODULE_PATH_BUDGET),
        );
        assert_ne!(
            python_public_module_name(&"x".repeat(PYTHON_MODULE_PATH_BUDGET + 1)),
            "x".repeat(PYTHON_MODULE_PATH_BUDGET + 1),
        );
    }

    #[test]
    fn shortened_modules_fail_on_collisions_with_readable_names() {
        let identity = TypeIdentity::named(TypeIdentityKind::Class, "", "x".repeat(80));
        let context = PythonProjectionContext::packaged([identity.clone()]).unwrap();
        let collision = TypeIdentity::named(
            TypeIdentityKind::Class,
            "",
            context.implementation_module(&identity),
        );
        let error = PythonProjectionContext::packaged([identity, collision]).unwrap_err();
        assert!(
            error.contains("Python implementation module collision"),
            "{error}"
        );
    }

    #[test]
    fn standalone_generics_keep_short_module_names_without_a_facade_budget() {
        let identity = TypeIdentity::closed_generic(
            TypeIdentityKind::Interface,
            "Windows.Foundation.Collections",
            "IIterator",
            [TypeIdentity::named(
                TypeIdentityKind::Interface,
                "Windows.Foundation",
                "IWwwFormUrlDecoderEntry",
            )],
        );
        let context = PythonProjectionContext::new([identity.clone()], false).unwrap();
        for module in [
            context.implementation_module(&identity),
            PythonProjectionContext::default().implementation_module(&identity),
        ] {
            assert_eq!(module, "i_iterator_i_www_form_url_decoder_entry");
        }
    }

    #[test]
    fn facade_shortening_keeps_a_valid_name_when_namespace_uses_the_budget() {
        let identity = TypeIdentity::named(
            TypeIdentityKind::Interface,
            "VeryLongNamespace".repeat(12),
            "IValue",
        );
        let context = PythonProjectionContext::packaged([identity.clone()]).unwrap();
        let public = context.public_module(&identity);
        assert_eq!(public, "i_value");
        let long = TypeIdentity::named(
            TypeIdentityKind::Interface,
            "VeryLongNamespace".repeat(12),
            "IValue".repeat(20),
        );
        let public = context.public_module(&long);
        assert!(public.encode_utf16().count() <= MIN_HASHED_MODULE_BUDGET);
        assert!(public.as_bytes()[0].is_ascii_alphabetic() || public.starts_with('_'));
    }

    #[test]
    fn snake_case_only_collapses_uint_word_boundaries() {
        assert_eq!(to_snake_case("MenuInt8"), "menu_int8");
        assert_eq!(to_snake_case("GpuInt32"), "gpu_int32");
        assert_eq!(to_snake_case("MenuUInt8"), "menu_uint8");
    }

    #[test]
    fn snake_case_preserves_acronym_regressions() {
        assert_eq!(to_snake_case("GUID"), "guid");
        assert_eq!(to_snake_case("IIDComponent"), "iid_component");
        assert_eq!(to_snake_case("HTMLParser"), "html_parser");
    }

    #[test]
    fn projection_context_collision_detection_uses_normalized_names() {
        let err = PythonProjectionContext::packaged([
            TypeIdentity::named(TypeIdentityKind::Interface, "Example", "UInt32"),
            TypeIdentity::named(TypeIdentityKind::Interface, "Example", "Uint32"),
        ])
        .err()
        .expect("normalized module name collision should fail");

        assert!(err.contains("Example.UInt32"), "{err}");
        assert!(err.contains("Example.Uint32"), "{err}");
        assert!(err.contains("example__uint32.py"), "{err}");
    }

    #[test]
    fn missing_context_identity_keeps_namespace_qualification() {
        let context = PythonProjectionContext::packaged([TypeIdentity::named(
            TypeIdentityKind::Class,
            "Microsoft.UI.Dispatching",
            "Other",
        )])
        .unwrap();
        assert_eq!(
            context.implementation_module(&TypeIdentity::named(
                TypeIdentityKind::Class,
                "Windows.System",
                "DispatcherQueue",
            )),
            "windows__system__dispatcher_queue"
        );
    }

    #[test]
    fn same_short_named_types_keep_namespace_facade_names_and_distinct_modules() {
        let left = TypeIdentity::named(TypeIdentityKind::Interface, "Example.Left", "IValue");
        let right = TypeIdentity::named(TypeIdentityKind::Interface, "Example.Right", "IValue");
        let context = PythonProjectionContext::packaged([left.clone(), right.clone()]).unwrap();

        assert_eq!(context.projected_name(&left), "IValue");
        assert_eq!(context.projected_name(&right), "IValue");
        assert_ne!(
            context.implementation_module(&left),
            context.implementation_module(&right)
        );
        assert!(!context.root_name_is_unambiguous(&left));
        assert!(!context.root_name_is_unambiguous(&right));
    }

    #[test]
    fn same_short_closed_generics_use_distinct_reference_aliases() {
        let closed = |namespace: &str| {
            TypeIdentity::closed_generic(
                TypeIdentityKind::Interface,
                namespace,
                "IBox",
                [TypeIdentity::Primitive {
                    name: "String".into(),
                }],
            )
        };
        let left = closed("Example.Left");
        let right = closed("Example.Right");
        let context = PythonProjectionContext::packaged([left.clone(), right.clone()]).unwrap();

        assert_eq!(context.projected_name(&left), "IBox_String");
        assert_eq!(context.projected_name(&right), "IBox_String");
        assert_ne!(
            context.reference_name(&left),
            context.reference_name(&right)
        );
    }

    #[test]
    fn closed_generic_names_preserve_nested_semantic_identity() {
        let point = |namespace| TypeIdentity::named(TypeIdentityKind::Struct, namespace, "Point");
        let vector = |argument| {
            TypeIdentity::closed_generic(
                TypeIdentityKind::Interface,
                "Windows.Foundation.Collections",
                "IVector",
                [argument],
            )
        };
        let left = vector(point("Example.Left"));
        let right = vector(point("Example.Right"));
        let nested_left = vector(left.clone());
        let nested_right = vector(right.clone());
        let context = PythonProjectionContext::packaged([
            left.clone(),
            right.clone(),
            nested_left.clone(),
            nested_right.clone(),
        ])
        .unwrap();

        assert_ne!(
            context.projected_name(&left),
            context.projected_name(&right)
        );
        assert_ne!(
            context.projected_name(&nested_left),
            context.projected_name(&nested_right)
        );
        assert_ne!(
            context.implementation_module(&nested_left),
            context.implementation_module(&nested_right)
        );
    }

    #[test]
    fn metadata_ambiguity_keeps_phased_generic_names_stable() {
        let closed = |namespace: &str| {
            TypeIdentity::closed_generic(
                TypeIdentityKind::Interface,
                "Example.Collections",
                "IBox",
                [TypeIdentity::named(
                    TypeIdentityKind::Struct,
                    namespace,
                    "Point",
                )],
            )
        };
        let left = closed("Example.Left");
        let right = closed("Example.Right");
        let left_phase = PythonProjectionContext::packaged_with_ambiguities(
            [left.clone()],
            ["Point".to_string()],
        )
        .unwrap();
        let right_phase = PythonProjectionContext::packaged_with_ambiguities(
            [right.clone()],
            ["Point".to_string()],
        )
        .unwrap();
        let combined = PythonProjectionContext::packaged_with_ambiguities(
            [left.clone(), right.clone()],
            ["Point".to_string()],
        )
        .unwrap();

        assert_eq!(
            left_phase.projected_name(&left),
            combined.projected_name(&left)
        );
        assert_eq!(
            right_phase.projected_name(&right),
            combined.projected_name(&right)
        );
        assert_ne!(
            left_phase.projected_name(&left),
            right_phase.projected_name(&right)
        );
    }

    #[test]
    fn ordinary_closed_generic_names_remain_compatible() {
        let reference = TypeIdentity::closed_generic(
            TypeIdentityKind::Interface,
            "Windows.Foundation",
            "IReference",
            [TypeIdentity::Primitive {
                name: "UInt32".into(),
            }],
        );
        let context = PythonProjectionContext::packaged([reference.clone()]).unwrap();

        assert_eq!(context.projected_name(&reference), "IReference_UInt32");
        assert_eq!(
            context.implementation_module(&reference),
            "windows__foundation__i_reference_uint32"
        );
    }

    #[test]
    fn canonical_hash_input_is_stable_and_kind_sensitive() {
        let interface = TypeIdentity::named(TypeIdentityKind::Interface, "Example", "Value");
        let runtime_class = TypeIdentity::named(TypeIdentityKind::Class, "Example", "Value");

        assert_eq!(interface.canonical_key(), interface.clone().canonical_key());
        assert_ne!(interface.canonical_key(), runtime_class.canonical_key());
        assert_ne!(interface, runtime_class);
    }

    #[test]
    fn closed_generic_projection_identity_does_not_replace_abi_identity() {
        let point = |namespace: &str| TypeMeta::Struct {
            namespace: namespace.into(),
            name: "Point".into(),
            fields: vec![],
        };
        let interface = |argument: TypeMeta| InterfaceMeta {
            name: "IBox_Point".into(),
            namespace: "Example.Collections".into(),
            iid: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into(),
            generic_piid: Some("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa".into()),
            generic_name: Some("IBox`1".into()),
            generic_args: vec![argument],
            ..Default::default()
        };
        let left = interface(point("Example.Left"));
        let right = interface(point("Example.Right"));

        assert_ne!(left.type_identity(), right.type_identity());
        let left_abi =
            crate::codegen::winrt::python::signature::py_interface_iid_expr(&left).unwrap();
        let right_abi =
            crate::codegen::winrt::python::signature::py_interface_iid_expr(&right).unwrap();
        assert_ne!(left_abi, right_abi);
        assert!(left_abi.contains("Example.Left.Point"));
        assert!(right_abi.contains("Example.Right.Point"));
    }
}
