// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python member plan: overload groups, public method names, private dispatch
//! names, and compatibility aliases.
//!
//! A plan is computed once per generated Python class from its WinRT
//! interfaces. The runtime (`.py`) and stub (`.pyi`) generators both render the
//! same plan, so they cannot disagree about which methods share a Python name,
//! the dispatch order of the overloads, the private name of each overload, or
//! which earlier names remain as aliases. Generators keep their own member
//! order and emit a group where its first method appears.
//!
//! All overloads of a WinRT method share one CLR (MethodDef) name, while
//! `[Overload]` gives each ABI slot a unique name. Python projects the
//! overloads of a CLR method as one dispatched method named after the CLR
//! name, so `IStorageFile.CopyAsync` is `copy_async` rather than
//! `copy_overload`, `copy_overload_default_options`, and so on. The
//! established suffix heuristics (`Foo2`, `FooOverload...`, `FooWithOptions`
//! next to `foo`) still merge on top of the CLR name.
//! `ThreadPool.RunAsync` deliberately keeps its three ABI names so its
//! original single-argument callable retains contextual lambda typing.
//!
//! Names are planned per Python class namespace: a runtime class shares one
//! namespace between its static and instance members, properties, event
//! helpers, and generated members. The plan never removes a public name and
//! never changes which overload an existing name reaches. A CLR-name group
//! keeps its previous names when its new name would collide with another
//! member, or when an existing name would lose one of its overloads or gain an
//! overload that could take its calls. Every previously emitted method name
//! that is no longer a public method stays as a compatibility alias: of the
//! exact implementation it called when it was a standalone method, otherwise of
//! the dispatcher that reaches its overloads.
//!
//! Interface implementation handlers keep one name per ABI slot and do not use
//! this module.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::codegen::winrt::extensions::winui;
use crate::codegen::winrt::shared::imports::{get_in_params, ireference_inner_type};
use crate::meta::{ClassMeta, InterfaceMeta, MethodMeta, ParamDirection, ParamMeta};
use crate::types::TypeMeta;

use super::collections::{
    CollectionKind, class_interface, interface_kind, observable_vector_identity,
    projected_interface_kind, runtime_mixin, type_kind,
};
use super::naming::{PythonProjectionContext, to_snake_case};
use super::native_types::{FoundationType, foundation_type};
use super::shared::{ICLOSABLE_IID, is_closable, requires_closable};
use super::signature::{
    LegacyGuardOverlap, LegacyPreservationPredicate, legacy_guard_overlap,
    py_dispatch_type_sort_key, py_has_permissive_guard,
};

const ITHREAD_POOL_STATICS_IID: &str = "b6bf67dd-84bd-44f8-ac1c-93ebcb9dba91";
const WORK_ITEM_HANDLER_IID: &str = "1d1a8b8b-fa66-414f-9cbd-b65fc99d17fa";

#[derive(Clone, Copy)]
enum ThreadPoolInput {
    Handler,
    Priority,
    Options,
}

impl ThreadPoolInput {
    fn matches(self, typ: &TypeMeta) -> bool {
        match (self, typ) {
            (
                Self::Handler,
                TypeMeta::Delegate {
                    namespace,
                    name,
                    iid,
                }
                | TypeMeta::Interface {
                    namespace,
                    name,
                    iid,
                },
            ) => {
                namespace == "Windows.System.Threading"
                    && name == "WorkItemHandler"
                    && iid.eq_ignore_ascii_case(WORK_ITEM_HANDLER_IID)
            }
            (
                Self::Priority,
                TypeMeta::Enum {
                    namespace,
                    name,
                    underlying,
                    ..
                },
            ) => {
                namespace == "Windows.System.Threading"
                    && name == "WorkItemPriority"
                    && underlying.as_ref() == &TypeMeta::I32
            }
            (
                Self::Options,
                TypeMeta::Enum {
                    namespace,
                    name,
                    underlying,
                    ..
                },
            ) => {
                namespace == "Windows.System.Threading"
                    && name == "WorkItemOptions"
                    && underlying.as_ref() == &TypeMeta::U32
            }
            _ => false,
        }
    }
}

/// Members inherited from the `collections.abc` bases of generated collection mixins.
const COLLECTION_MIXIN_MEMBERS: &[&str] = &[
    "append",
    "clear",
    "count",
    "extend",
    "get",
    "index",
    "insert",
    "items",
    "keys",
    "pop",
    "popitem",
    "remove",
    "reverse",
    "setdefault",
    "update",
    "values",
];

/// One overload of a planned method group.
pub(crate) struct Candidate<'a> {
    pub(crate) interface: &'a InterfaceMeta,
    pub(crate) method: &'a MethodMeta,
    /// Attribute implementing this overload: the group name when it is the only
    /// candidate, otherwise its private dispatch name.
    pub(crate) attribute: String,
    /// Whether this group defines the implementation attribute. Compatibility
    /// dispatchers may also call an implementation defined by its canonical
    /// CLR-name group.
    pub(crate) define: bool,
    /// Predicates that identify values accepted by the former guard-free
    /// method and therefore reserve this call for the exact legacy tier.
    pub(crate) legacy_preservation: Option<LegacyPreservation>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LegacyPreservation {
    pub(crate) strict: Option<Vec<LegacyPreservationPredicate>>,
    pub(crate) permissive: Option<Vec<LegacyPreservationPredicate>>,
}

/// Methods projected as one Python method, in dispatch order.
pub(crate) struct MethodGroup<'a> {
    pub(crate) name: String,
    pub(crate) candidates: Vec<Candidate<'a>>,
    /// The exact formerly standalone method to call, without type guards,
    /// when no typed overload candidate accepts the call.
    pub(crate) legacy_fallback: Option<LegacyFallback<'a>>,
}

pub(crate) struct LegacyFallback<'a> {
    pub(crate) method: &'a MethodMeta,
    pub(crate) attribute: String,
}

/// A previously emitted method name kept as a class attribute alias.
pub(crate) struct Alias<'a> {
    pub(crate) name: String,
    /// Attribute the alias is bound to.
    pub(crate) target: String,
    /// Exact former dispatcher retained when the broader target could select a
    /// different native method for a previously successful call.
    pub(crate) dispatcher: Option<MethodGroup<'a>>,
    /// Methods whose signatures the stub declares for this name.
    pub(crate) signatures: Vec<&'a MethodMeta>,
}

/// A member of a Python class in generator order.
pub(crate) enum PlannedMember<'p, 'a> {
    /// Property accessor or event method, emitted by its own rules.
    Accessor(&'a InterfaceMeta, &'a MethodMeta),
    /// The first appearance of a method group.
    Group(&'p MethodGroup<'a>),
}

/// Member plan for one scope (static or instance members) of a Python class.
pub(crate) struct ScopePlan<'a> {
    groups: Vec<MethodGroup<'a>>,
    group_of: HashMap<*const MethodMeta, usize>,
    aliases: Vec<Alias<'a>>,
    previous_attributes: HashMap<*const MethodMeta, String>,
    defined_names: HashSet<String>,
    pub(crate) collection_helpers: CollectionHelperPlan,
    pub(crate) closable_helpers: ClosableHelperPlan,
    #[cfg(test)]
    fallbacks: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClosableHelperPlan {
    pub(crate) close: bool,
    pub(crate) context: bool,
}

impl ClosableHelperPlan {
    fn new(interface: &InterfaceMeta, names: &HashSet<String>) -> Self {
        if !requires_closable(interface)
            || ["__enter__", "__exit__", "_closed"]
                .iter()
                .any(|name| names.contains(*name))
        {
            return Self::default();
        }
        if is_closable(interface) {
            // Keep IClosable.Close's metadata projection and native repeat-call semantics.
            let native_close = interface.methods.len() == 1
                && interface.methods.iter().any(|method| {
                    method.name == "Close"
                        && method.vtable_index == 6
                        && method.params.is_empty()
                        && method.return_type.is_none()
                        && !is_accessor(method)
                })
                && names.contains("close");
            return Self {
                close: false,
                context: native_close,
            };
        }
        let available = !names.contains("close");
        Self {
            close: available,
            context: available,
        }
    }
}

/// Refine inherited helpers only when no native member owns their Python name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CollectionHelperPlan {
    pub(crate) update: bool,
    pub(crate) setdefault: bool,
    pub(crate) extend: bool,
    pub(crate) iadd: bool,
    pub(crate) get: bool,
    pub(crate) pop: bool,
    pub(crate) getitem: bool,
    pub(crate) setitem: bool,
    pub(crate) delitem: bool,
}

impl CollectionHelperPlan {
    fn new(iface: Option<&InterfaceMeta>, names: &HashSet<String>) -> Self {
        let kind = iface.and_then(projected_interface_kind);
        let mapping = kind == Some(CollectionKind::MutableMapping);
        let sequence = kind == Some(CollectionKind::MutableSequence);
        let extend = sequence && !names.contains("extend");
        Self {
            update: mapping && !names.contains("update"),
            setdefault: mapping && !names.contains("setdefault"),
            extend,
            // Inherited += calls self.extend; do not refine its input contract
            // when a native member, property or alias owns that operation.
            iadd: extend && !names.contains("__iadd__"),
            get: mapping && !names.contains("get"),
            pop: mapping && !names.contains("pop"),
            getitem: mapping && !names.contains("__getitem__"),
            setitem: mapping && !names.contains("__setitem__"),
            delitem: mapping && !names.contains("__delitem__"),
        }
    }
}

impl<'a> ScopePlan<'a> {
    /// Walk members in generator order, yielding each method group once, at its
    /// first method.
    pub(crate) fn members<'p>(
        &'p self,
        methods: impl IntoIterator<Item = (&'a InterfaceMeta, &'a MethodMeta)>,
    ) -> Vec<PlannedMember<'p, 'a>> {
        let mut emitted = HashSet::new();
        let mut members = Vec::new();
        for (interface, method) in methods {
            match self.group_of.get(&(method as *const MethodMeta)) {
                Some(&index) => {
                    if emitted.insert(index) {
                        members.push(PlannedMember::Group(&self.groups[index]));
                    }
                }
                None => {
                    assert!(
                        is_accessor(method),
                        "method {} is not part of this member plan",
                        method.name
                    );
                    members.push(PlannedMember::Accessor(interface, method));
                }
            }
        }
        members
    }

    /// The attribute implementing `method`, or `None` for accessors.
    pub(crate) fn attribute(&self, method: &MethodMeta) -> Option<&str> {
        let group = &self.groups[*self.group_of.get(&(method as *const MethodMeta))?];
        group
            .candidates
            .iter()
            .find(|candidate| std::ptr::eq(candidate.method, method))
            .map(|candidate| candidate.attribute.as_str())
    }

    /// The attribute that implemented `method` before CLR-name grouping. Used
    /// only where generated dispatch order depended on attribute names.
    pub(crate) fn previous_attribute(&self, method: &MethodMeta) -> Option<&str> {
        self.previous_attributes
            .get(&(method as *const MethodMeta))
            .map(String::as_str)
    }

    /// Whether this scope already defines a member with `name`.
    pub(crate) fn has_defined_name(&self, name: &str) -> bool {
        self.defined_names.contains(name)
    }

    /// Previously emitted names kept as aliases, sorted by name.
    pub(crate) fn aliases(&self) -> &[Alias<'a>] {
        &self.aliases
    }

    /// True when `target` is defined by a multi-candidate group in this scope
    /// whose candidates all share the same deprecation message (so the
    /// deprecation decorator sits on the public dispatcher instead of `target`).
    pub(crate) fn is_target_suppressed_by_uniform_group(&self, target: &str) -> bool {
        self.groups.iter().any(|group| {
            group.candidates.len() > 1
                && group
                    .candidates
                    .first()
                    .and_then(|c| c.method.deprecated.as_deref())
                    .is_some_and(|first| {
                        group
                            .candidates
                            .iter()
                            .all(|c| c.method.deprecated.as_deref() == Some(first))
                    })
                && group
                    .candidates
                    .iter()
                    .any(|c| c.define && c.attribute == target)
        })
    }

    /// CLR names that kept their previous Python names because of a collision.
    #[cfg(test)]
    pub(crate) fn fallbacks(&self) -> &[String] {
        &self.fallbacks
    }
}

/// Member plans for a runtime class; its static and instance members share
/// one Python class namespace.
pub(crate) struct ClassMemberPlan<'a> {
    pub(crate) statics: ScopePlan<'a>,
    pub(crate) instance: ScopePlan<'a>,
}

impl<'a> ClassMemberPlan<'a> {
    pub(crate) fn new(class: &'a ClassMeta, context: &PythonProjectionContext) -> Self {
        let statics = class
            .factory_interfaces
            .iter()
            .chain(class.static_interfaces.iter())
            .collect();
        let instance = class_instance_interfaces(class).collect();
        let reserved = class_reserved_names(class, context);
        let mut scopes = plan_scopes_with_context(
            &[statics, instance],
            &reserved,
            context,
            &class_abi_name_exceptions(class),
        )
        .into_iter();
        let statics = scopes.next().expect("static scope");
        let mut instance = scopes.next().expect("instance scope");
        let names = statics
            .defined_names
            .union(&instance.defined_names)
            .cloned()
            .collect();
        instance.collection_helpers = CollectionHelperPlan::new(class_interface(class), &names);
        Self { statics, instance }
    }
}

fn class_abi_name_exceptions(class: &ClassMeta) -> BTreeSet<(usize, String)> {
    if class.namespace != "Windows.System.Threading" || class.name != "ThreadPool" {
        return BTreeSet::new();
    }
    let interfaces = class
        .static_interfaces
        .iter()
        .filter(|interface| {
            interface.namespace == class.namespace
                && interface.name == "IThreadPoolStatics"
                && interface.iid.eq_ignore_ascii_case(ITHREAD_POOL_STATICS_IID)
        })
        .collect::<Vec<_>>();
    let [interface] = interfaces.as_slice() else {
        return BTreeSet::new();
    };
    let expected: [(&str, usize, &[(&str, ThreadPoolInput)]); 3] = [
        ("RunAsync", 6, &[("handler", ThreadPoolInput::Handler)]),
        (
            "RunWithPriorityAsync",
            7,
            &[
                ("handler", ThreadPoolInput::Handler),
                ("priority", ThreadPoolInput::Priority),
            ],
        ),
        (
            "RunWithPriorityAndOptionsAsync",
            8,
            &[
                ("handler", ThreadPoolInput::Handler),
                ("priority", ThreadPoolInput::Priority),
                ("options", ThreadPoolInput::Options),
            ],
        ),
    ];
    let methods = interface
        .methods
        .iter()
        .filter(|method| method.raw_name == "RunAsync")
        .collect::<Vec<_>>();
    if methods.len() != expected.len()
        || !expected.iter().all(|(name, slot, parameters)| {
            methods.iter().any(|method| {
                method.name == *name
                    && method.vtable_index == *slot
                    && !is_accessor(method)
                    && method.return_type.as_ref() == Some(&TypeMeta::AsyncAction)
                    && method.params.len() == parameters.len()
                    && method.params.iter().zip(parameters.iter()).all(
                        |(param, (expected_name, expected_type))| {
                            param.direction == ParamDirection::In
                                && to_snake_case(&param.name) == *expected_name
                                && expected_type.matches(&param.typ)
                        },
                    )
            })
        })
    {
        return BTreeSet::new();
    }

    // Keep the original single-argument callback contextually typed by mypy.
    BTreeSet::from([(0, "run_async".to_string())])
}

/// Interfaces whose methods are flattened onto a Python interface wrapper.
///
/// Delegates, `IObservableVector`, `IObservableMap`, and `IPropertySet` keep
/// only their own methods because the observable collections inherit their
/// mutable companion directly at runtime and in stubs. All other interfaces
/// flatten their transitive `required_interfaces` (excluding `IClosable`,
/// handled by `ClosableHelperPlan`) so sub-interfaces expose every required
/// member directly without Python diamond/MRO conflicts.
pub(crate) fn interface_instance_interfaces(interface: &InterfaceMeta) -> Vec<&InterfaceMeta> {
    if interface.is_delegate()
        || super::collections::observable_collection_identity(interface).is_some()
        || super::collections::is_property_set(interface)
    {
        return vec![interface];
    }
    let mut interfaces = vec![interface];
    for req in &interface.required_interfaces {
        if req.iid == ICLOSABLE_IID || req.is_delegate() {
            continue;
        }
        if !interfaces
            .iter()
            .any(|existing| existing.type_identity() == req.type_identity())
        {
            interfaces.push(req);
        }
    }
    interfaces
}

/// Member plan for an interface wrapper class.
pub(crate) fn interface_member_plan<'a>(
    interface: &'a InterfaceMeta,
    context: &PythonProjectionContext,
) -> ScopePlan<'a> {
    let mut plan = plan_scopes_with_context(
        &[interface_instance_interfaces(interface)],
        &interface_reserved_names(interface),
        context,
        &BTreeSet::new(),
    )
    .pop()
    .expect("interface scope");
    plan.collection_helpers = CollectionHelperPlan::new(Some(interface), &plan.defined_names);
    plan.closable_helpers = ClosableHelperPlan::new(interface, &plan.defined_names);
    plan
}

/// Interfaces whose methods are projected as instance members of a runtime class.
pub(crate) fn class_instance_interfaces(class: &ClassMeta) -> impl Iterator<Item = &InterfaceMeta> {
    class
        .default_interface
        .iter()
        .chain(class.required_interfaces.iter())
        .filter(|interface| interface.iid != ICLOSABLE_IID)
}

pub(crate) fn is_accessor(method: &MethodMeta) -> bool {
    method.is_property_getter
        || method.is_property_setter
        || method.is_event_add
        || method.is_event_remove
}

/// One indivisible descriptor (or event family) in a declaring interface's
/// QI-dispatching view. Indices address only that interface's own methods.
#[derive(Debug)]
pub(super) struct CastMember {
    pub names: Vec<String>,
    pub methods: Vec<usize>,
}

pub(super) fn cast_members(iface: &InterfaceMeta) -> Vec<CastMember> {
    if iface.iid.is_empty()
        || iface.generic_piid.is_some()
        || iface.is_delegate()
        || is_closable(iface)
        || iface.iid.eq_ignore_ascii_case(ISTRINGABLE_IID)
        || projected_interface_kind(iface).is_some()
    {
        return Vec::new();
    }
    let mut members = Vec::new();
    let mut claimed = HashSet::new();
    let mut collisions = HashSet::new();
    for (index, method) in iface.methods.iter().enumerate() {
        if method.is_property_setter || method.is_event_remove {
            continue;
        }
        let mut methods = vec![index];
        let names =
            if method.is_property_getter {
                let Some(suffix) = method.name.strip_prefix("get_") else {
                    continue;
                };
                if !get_in_params(method).is_empty() {
                    continue;
                }
                if let Some(setter) = iface.methods.iter().position(|m| {
                    m.is_property_setter && m.name.strip_prefix("put_") == Some(suffix)
                }) {
                    methods.push(setter);
                }
                vec![to_snake_case(suffix)]
            } else if method.is_event_add {
                let Some(suffix) = method.name.strip_prefix("add_") else {
                    continue;
                };
                let Some(remove) = iface.methods.iter().position(|m| {
                    m.is_event_remove && m.name.strip_prefix("remove_") == Some(suffix)
                }) else {
                    continue;
                };
                methods.push(remove);
                event_names(&to_snake_case(suffix)).into()
            } else {
                vec![abi_name(method)]
            };
        for name in &names {
            if !claimed.insert(name.clone()) {
                collisions.insert(name.clone());
            }
        }
        members.push(CastMember { names, methods });
    }
    members.retain(|member| member.names.iter().all(|name| !collisions.contains(name)));
    members
}

pub(super) const ISTRINGABLE_IID: &str = "96369f54-8eb6-48f0-abce-c1b211e627c3";

#[derive(Default)]
pub(crate) struct ClassMixins {
    pub sources: Vec<(String, Vec<String>)>,
    delegated: HashSet<*const MethodMeta>,
}

impl ClassMixins {
    pub fn delegates(&self, member: &PlannedMember<'_, '_>) -> bool {
        let method = match member {
            PlannedMember::Accessor(_, method) => *method,
            PlannedMember::Group(group) => group.candidates[0].method,
        };
        self.delegated.contains(&std::ptr::from_ref(method))
    }
}

impl ClassMemberPlan<'_> {
    pub(super) fn mixins(
        &self,
        class: &ClassMeta,
        context: &PythonProjectionContext,
        shared_iids: &HashSet<String>,
    ) -> ClassMixins {
        let mut result = ClassMixins::default();
        if !class
            .required_interfaces
            .iter()
            .any(|iface| context.has_cast_mixin(iface))
            || super::collections::CollectionInputContract::for_class(class)
                != super::collections::CollectionInputContract::General
        {
            return result;
        }

        // Count all owners before omitting anything. A getter and its setter
        // must account for the entire property, likewise all four event names.
        let mut reserved = class_helper_names(class, context);
        reserved.extend(self.statics.defined_names.iter().cloned());
        reserved.extend(
            class
                .overridable_interfaces
                .iter()
                .flat_map(|iface| &iface.methods)
                .map(super::implementation::overridable_method_name),
        );
        for alias in &self.instance.aliases {
            reserved.insert(alias.name.clone());
            reserved.insert(alias.target.clone());
        }
        let mut owners = HashMap::<String, usize>::new();
        for group in &self.instance.groups {
            match group.candidates.as_slice() {
                [c] if c.define
                    && c.attribute == group.name
                    && group.name == abi_name(c.method) =>
                {
                    *owners.entry(group.name.clone()).or_default() += 1;
                }
                _ => {
                    reserved.insert(group.name.clone());
                    reserved.extend(group.candidates.iter().map(|c| c.attribute.clone()));
                }
            }
        }
        let mut keys = HashSet::new();
        for method in class_instance_interfaces(class).flat_map(|i| &i.methods) {
            insert_accessor_names(method, false, &mut keys);
            for name in keys.drain() {
                *owners.entry(name).or_default() += 1;
            }
        }
        for iface in &class.required_interfaces {
            if !context.has_cast_mixin(iface)
                || !shared_iids.contains(&iface.iid)
                || class
                    .default_interface
                    .iter()
                    .chain(&class.overridable_interfaces)
                    .any(|other| other.iid == iface.iid)
            {
                continue;
            }
            let mut names = Vec::new();
            for member in cast_members(iface) {
                if member.names.iter().any(|name| {
                    reserved.contains(name) || owners.get(name) != Some(&member.methods.len())
                }) || member.methods.iter().any(|&index| {
                    super::type_helpers::py_method_outputs(&iface.methods[index])
                        .iter()
                        .any(|(_, typ)| {
                            matches!(typ, TypeMeta::RuntimeClass { namespace, name, .. }
                            if namespace == &class.namespace && name == &class.name)
                        })
                }) {
                    continue;
                }
                names.extend(member.names);
                result.delegated.extend(
                    member
                        .methods
                        .iter()
                        .map(|&index| std::ptr::from_ref(&iface.methods[index])),
                );
            }
            if !names.is_empty() {
                result
                    .sources
                    .push((context.implementation_module_for_interface(iface), names));
            }
        }
        result
    }
}

/// Snake-case ABI name of a method: its public name before CLR-name grouping.
fn abi_name(method: &MethodMeta) -> String {
    to_snake_case(&method.name)
}

/// Snake-case CLR (MethodDef) name shared by every overload of a method.
fn clr_name(method: &MethodMeta) -> String {
    if method.raw_name.is_empty() {
        abi_name(method)
    } else {
        to_snake_case(&method.raw_name)
    }
}

/// Merge `foo2`, `foo_overload...`, and `foo_with_options` into an existing `foo`.
fn suffix_group_key(name: &str, names: &HashSet<String>) -> String {
    let mut candidates = Vec::new();
    if let Some((base, _)) = name.split_once("_overload") {
        candidates.push(base);
    }
    if let Some(base) = name.strip_suffix("_with_options") {
        candidates.push(base);
    }
    let numeric_base = name.trim_end_matches(|character: char| character.is_ascii_digit());
    if numeric_base.len() < name.len() {
        candidates.push(numeric_base);
    }
    candidates
        .into_iter()
        .find(|base| !base.is_empty() && names.contains(*base))
        .map(str::to_string)
        .unwrap_or_else(|| name.to_string())
}

pub(crate) fn private_overload_names<'a>(
    public_name: &str,
    methods: impl IntoIterator<Item = &'a MethodMeta>,
) -> Vec<String> {
    let base_names = methods
        .into_iter()
        .map(|method| format!("_{public_name}_{}", method.vtable_index))
        .collect::<Vec<_>>();
    base_names
        .iter()
        .enumerate()
        .map(|(index, base)| {
            if base_names
                .iter()
                .filter(|candidate| *candidate == base)
                .count()
                > 1
            {
                format!("{base}_{index}")
            } else {
                base.clone()
            }
        })
        .collect()
}

fn event_names(event: &str) -> [String; 4] {
    ["on", "off", "subscribe", "once"].map(|prefix| format!("{prefix}_{event}"))
}

fn insert_accessor_names(method: &MethodMeta, is_static: bool, names: &mut HashSet<String>) {
    if is_static {
        if method.is_property_getter && get_in_params(method).is_empty() {
            let property = method.name.strip_prefix("get_").unwrap_or(&method.name);
            names.insert(format!("get_{}", to_snake_case(property)));
        } else if is_accessor(method) {
            names.insert(abi_name(method));
        }
    } else if method.is_property_getter {
        names.insert(to_snake_case(
            method.name.strip_prefix("get_").unwrap_or(&method.name),
        ));
    } else if method.is_property_setter {
        let property = to_snake_case(method.name.strip_prefix("put_").unwrap_or(&method.name));
        names.insert(format!("set_{property}"));
        names.insert(property);
    } else if method.is_event_add || method.is_event_remove {
        let event = to_snake_case(
            method
                .name
                .strip_prefix("add_")
                .or_else(|| method.name.strip_prefix("remove_"))
                .unwrap_or(&method.name),
        );
        names.extend(event_names(&event));
    }
}

/// Non-method names in a runtime class namespace: accessors and generated members.
fn class_reserved_names(class: &ClassMeta, context: &PythonProjectionContext) -> HashSet<String> {
    let mut names = class_helper_names(class, context);
    for method in class_instance_interfaces(class).flat_map(|interface| interface.methods.iter()) {
        insert_accessor_names(method, false, &mut names);
    }
    for method in class
        .factory_interfaces
        .iter()
        .chain(class.static_interfaces.iter())
        .flat_map(|interface| interface.methods.iter())
    {
        insert_accessor_names(method, true, &mut names);
    }
    names
}

fn class_helper_names(class: &ClassMeta, context: &PythonProjectionContext) -> HashSet<String> {
    let mut names = HashSet::from(["as_interface".to_string()]);
    let factory_names = class
        .factory_interfaces
        .iter()
        .flat_map(|interface| interface.methods.iter())
        .map(abi_name)
        .collect::<Vec<_>>();
    if class.has_default_activation() {
        let default_constructor = if factory_names.iter().any(|name| name.starts_with("create")) {
            "create_default"
        } else {
            "create"
        };
        names.insert(default_constructor.to_string());
    } else if !factory_names.iter().any(|name| name == "create")
        && class.factory_interfaces.iter().any(|interface| {
            class.is_public_constructor_factory(interface)
                && interface.methods.iter().any(|method| {
                    method.name == "CreateInstance"
                        && get_in_params(method).is_empty()
                        && matches!(
                            method.return_type.as_ref(),
                            Some(TypeMeta::RuntimeClass { namespace, name, .. })
                                if namespace == &class.namespace && name == &class.name
                        )
                })
        })
    {
        names.insert("create".to_string());
    }
    if class
        .required_interfaces
        .iter()
        .any(|interface| interface.iid == ICLOSABLE_IID)
    {
        names.insert("close".to_string());
    }
    if crate::codegen::winrt::is_buffer_class(&class.namespace, &class.name) {
        names.extend(["from_bytes".to_string(), "to_bytes".to_string()]);
    }
    if winui::is_dispatcher_queue(class) {
        names.extend([
            "enqueue_async".to_string(),
            "enqueue_with_priority_async".to_string(),
        ]);
    }
    if winui::resolve_application_bootstrap_with(class, |ns, name| context.has_named_type(ns, name))
        .is_some()
    {
        names.extend([
            "create".to_string(),
            "create_with_metadata_provider".to_string(),
        ]);
    }
    if class.is_composable() {
        names.insert("register_xaml_runtime_class".to_string());
    }
    if class_interface(class)
        .and_then(interface_kind)
        .and_then(runtime_mixin)
        .is_some()
    {
        names.extend(COLLECTION_MIXIN_MEMBERS.iter().map(|name| name.to_string()));
    }
    names
}

/// Non-method names in an interface wrapper class: accessors and generated members.
fn interface_reserved_names(interface: &InterfaceMeta) -> HashSet<String> {
    let mut names = [
        "as_interface",
        "as_map",
        "as_vector",
        "create",
        "from_bytes",
        "from_implementation",
        "from_value",
        "implement",
        "implementation",
        "release_callbacks",
        "to_bytes",
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<HashSet<_>>();
    for source in interface_instance_interfaces(interface) {
        for method in &source.methods {
            insert_accessor_names(method, false, &mut names);
        }
    }
    if projected_interface_kind(interface)
        .and_then(runtime_mixin)
        .is_some()
        || observable_vector_identity(interface).is_some()
    {
        names.extend(COLLECTION_MIXIN_MEMBERS.iter().map(|name| name.to_string()));
    }
    names
}

struct Entry<'a> {
    interface: &'a InterfaceMeta,
    method: &'a MethodMeta,
    scope: usize,
    abi: String,
    abi_key: String,
    clr_key: String,
}

type Groups = Vec<BTreeMap<String, Vec<usize>>>;

#[cfg(test)]
fn plan_scopes<'a>(
    scopes: &[Vec<&'a InterfaceMeta>],
    reserved: &HashSet<String>,
) -> Vec<ScopePlan<'a>> {
    plan_scopes_with_context(
        scopes,
        reserved,
        &PythonProjectionContext::default(),
        &BTreeSet::new(),
    )
}

/// Plan the scopes of one Python class namespace; `reserved` holds its
/// non-method member names.
fn plan_scopes_with_context<'a>(
    scopes: &[Vec<&'a InterfaceMeta>],
    reserved: &HashSet<String>,
    context: &PythonProjectionContext,
    abi_name_exceptions: &BTreeSet<(usize, String)>,
) -> Vec<ScopePlan<'a>> {
    let mut entries = Vec::new();
    for (scope, interfaces) in scopes.iter().enumerate() {
        let methods = interfaces
            .iter()
            .flat_map(|interface| {
                interface
                    .methods
                    .iter()
                    .map(move |method| (*interface, method))
            })
            .filter(|(_, method)| !is_accessor(method))
            .collect::<Vec<_>>();
        let abi_names = methods
            .iter()
            .map(|(_, method)| abi_name(method))
            .collect::<HashSet<_>>();
        let clr_names = methods
            .iter()
            .map(|(_, method)| clr_name(method))
            .collect::<HashSet<_>>();
        for (interface, method) in methods {
            let abi = abi_name(method);
            entries.push(Entry {
                interface,
                method,
                scope,
                abi_key: suffix_group_key(&abi, &abi_names),
                clr_key: suffix_group_key(&clr_name(method), &clr_names),
                abi,
            });
        }
    }
    let dispatch_order = |members: &[usize]| {
        let mut ordered = members.to_vec();
        ordered.sort_by(|left, right| {
            cmp_python_dispatch_methods(entries[*left].method, entries[*right].method)
        });
        ordered
    };
    let equivalent = |left: usize, right: usize| {
        left == right || equivalent_overloads(entries[left].method, entries[right].method)
    };
    // The overloads a group dispatched to, without duplicates that dispatch
    // always shadowed (the same method on two interfaces).
    let reachable = |members: &[usize]| {
        let mut kept = Vec::<usize>::new();
        for index in dispatch_order(members) {
            if !kept.iter().any(|&other| equivalent(other, index)) {
                kept.push(index);
            }
        }
        kept
    };
    let preservation =
        |legacy: usize, candidate: usize| -> Result<Option<LegacyPreservation>, ()> {
            if legacy == candidate {
                return Ok(None);
            }
            let strict = legacy_guard_overlap(
                entries[legacy].method,
                entries[candidate].method,
                false,
                context,
            );
            let has_permissive = get_in_params(entries[candidate].method)
                .iter()
                .any(|param| py_has_permissive_guard(&param.typ, context));
            let permissive = has_permissive.then(|| {
                legacy_guard_overlap(
                    entries[legacy].method,
                    entries[candidate].method,
                    true,
                    context,
                )
            });
            if strict == LegacyGuardOverlap::Unknown
                || permissive.as_ref() == Some(&LegacyGuardOverlap::Unknown)
            {
                return Err(());
            }
            let strict = match strict {
                LegacyGuardOverlap::Preserve(predicates) => Some(predicates),
                LegacyGuardOverlap::Disjoint => None,
                LegacyGuardOverlap::Unknown => unreachable!("handled above"),
            };
            let permissive = match permissive {
                Some(LegacyGuardOverlap::Preserve(predicates)) => Some(predicates),
                Some(LegacyGuardOverlap::Disjoint) | None => None,
                Some(LegacyGuardOverlap::Unknown) => unreachable!("handled above"),
            };
            Ok((strict.is_some() || permissive.is_some())
                .then_some(LegacyPreservation { strict, permissive }))
        };

    // Names emitted before CLR-name grouping, mapped to the group each reached.
    let mut previous_groups: Groups = vec![BTreeMap::new(); scopes.len()];
    for (index, entry) in entries.iter().enumerate() {
        previous_groups[entry.scope]
            .entry(entry.abi_key.clone())
            .or_default()
            .push(index);
    }
    let mut existing: Vec<BTreeMap<String, String>> = vec![BTreeMap::new(); scopes.len()];
    for (scope, groups) in previous_groups.iter().enumerate() {
        for key in groups.keys() {
            existing[scope].insert(key.clone(), key.clone());
        }
    }
    for entry in &entries {
        existing[entry.scope]
            .entry(entry.abi.clone())
            .or_insert_with(|| entry.abi_key.clone());
    }

    let mut fallback = abi_name_exceptions.clone();
    let groups = loop {
        let key_of = |index: usize| -> &String {
            let entry = &entries[index];
            if fallback.contains(&(entry.scope, entry.clr_key.clone())) {
                &entry.abi_key
            } else {
                &entry.clr_key
            }
        };
        let mut groups: Groups = vec![BTreeMap::new(); scopes.len()];
        for (index, entry) in entries.iter().enumerate() {
            groups[entry.scope]
                .entry(key_of(index).clone())
                .or_default()
                .push(index);
        }
        let mut blamed = BTreeSet::new();
        let can_fall_back = |members: &[usize]| {
            members.iter().any(|&index| {
                !fallback.contains(&(entries[index].scope, entries[index].clr_key.clone()))
            })
        };
        let mut blame = |members: &[usize]| {
            for &index in members {
                let key = (entries[index].scope, entries[index].clr_key.clone());
                if !fallback.contains(&key) {
                    blamed.insert(key);
                }
            }
        };
        let covers_exact = |members: &[usize], index: usize| members.contains(&index);
        let covers_shape = |members: &[usize], index: usize| {
            members.iter().any(|&member| equivalent(member, index))
        };
        // Whether a new overload could take a call that reached `expected`.
        let takes_calls = |members: &[usize], expected: &[usize]| {
            members.iter().any(|&member| {
                !covers_shape(expected, member)
                    && expected.iter().any(|&index| {
                        if expected.len() == 1 {
                            preservation(index, member).is_err()
                        } else {
                            overloads_may_overlap(entries[member].method, entries[index].method)
                        }
                    })
            })
        };
        for scope in 0..scopes.len() {
            for (name, previous_key) in &existing[scope] {
                let previous_members = &previous_groups[scope][previous_key];
                let expected = reachable(previous_members);
                if let Some(members) = groups[scope].get(name) {
                    // An existing public method keeps every overload it reached
                    // and gains none that could take its calls.
                    for &index in &expected {
                        if covers_exact(members, index) || covers_shape(members, index) {
                            continue;
                        }
                        if can_fall_back(members) {
                            blame(members);
                        } else {
                            // The name already kept its previous meaning; return
                            // the overload that moved to another CLR-name group.
                            blame(&groups[scope][key_of(index)]);
                        }
                    }
                    if takes_calls(members, &expected) {
                        blame(members);
                    }
                } else if previous_members.len() > 1 {
                    // A former dispatcher becomes an alias of the dispatcher that
                    // now owns all of its overloads.
                    let targets = expected
                        .iter()
                        .map(|&index| key_of(index))
                        .collect::<BTreeSet<_>>();
                    for target in &targets {
                        let members = &groups[scope][*target];
                        if targets.len() > 1 || takes_calls(members, &expected) {
                            blame(members);
                        }
                    }
                }
            }
            for (name, members) in &groups[scope] {
                if existing[scope].contains_key(name) {
                    continue;
                }
                let collides = reserved.contains(name)
                    || (0..scopes.len()).any(|other| {
                        other != scope
                            && (existing[other].contains_key(name)
                                || groups[other].contains_key(name))
                    });
                if collides {
                    blame(members);
                }
            }
        }
        if blamed.is_empty() {
            break groups;
        }
        fallback.extend(blamed);
    };

    // An existing name can now be the documented name of a different,
    // identically shaped interface method. Keep its old dispatcher exact by
    // prepending the methods it previously dispatched to, while the same
    // implementations remain available from their canonical CLR-name group.
    let mut effective_groups = groups.clone();
    let mut compatibility_dispatchers = BTreeSet::new();
    for scope in 0..scopes.len() {
        for (name, previous_key) in &existing[scope] {
            let Some(members) = groups[scope].get(name) else {
                continue;
            };
            let expected = reachable(&previous_groups[scope][previous_key]);
            let current = reachable(members);
            let needs_compatibility_dispatcher = expected.iter().any(|&index| {
                !current.contains(&index) && members.iter().any(|&member| equivalent(member, index))
            });
            if !needs_compatibility_dispatcher {
                continue;
            }
            let mut combined = dispatch_order(&previous_groups[scope][previous_key]);
            let extras = dispatch_order(members)
                .into_iter()
                .filter(|index| !combined.contains(index))
                .collect::<Vec<_>>();
            combined.extend(extras);
            effective_groups[scope].insert(name.clone(), combined);
            compatibility_dispatchers.insert((scope, name.clone()));
        }
    }

    let previous_attributes = |name: &str, members: &[usize]| {
        let ordered = dispatch_order(members);
        let names = if ordered.len() == 1 {
            vec![name.to_string()]
        } else {
            private_overload_names(name, ordered.iter().map(|&index| entries[index].method))
        };
        ordered.into_iter().zip(names).collect::<Vec<_>>()
    };
    (0..scopes.len())
        .map(|scope| {
            let primary_group_of = groups[scope]
                .iter()
                .flat_map(|(name, members)| members.iter().map(move |&index| (index, name.clone())))
                .collect::<HashMap<_, _>>();
            let borrowed = effective_groups[scope]
                .iter()
                .flat_map(|(name, members)| {
                    members
                        .iter()
                        .copied()
                        .filter(|index| primary_group_of[index] != *name)
                })
                .collect::<HashSet<_>>();
            let mut attribute_of = HashMap::new();
            for (name, members) in &groups[scope] {
                let ordered = dispatch_order(members);
                let names = if effective_groups[scope][name].len() == 1
                    && members.iter().all(|index| !borrowed.contains(index))
                {
                    vec![name.clone()]
                } else {
                    private_overload_names(name, ordered.iter().map(|&index| entries[index].method))
                };
                attribute_of.extend(ordered.into_iter().zip(names));
            }

            let mut ordered_groups = effective_groups[scope].iter().collect::<Vec<_>>();
            ordered_groups.sort_by_key(|(name, _)| groups[scope][*name][0]);
            let mut plan_groups = Vec::with_capacity(ordered_groups.len());
            let mut group_of = HashMap::new();
            for (position, (name, members)) in ordered_groups.into_iter().enumerate() {
                let ordered = if compatibility_dispatchers.contains(&(scope, name.clone())) {
                    members.clone()
                } else {
                    dispatch_order(members)
                };
                let legacy_index = existing[scope].get(name).and_then(|previous_key| {
                    let previous = &previous_groups[scope][previous_key];
                    (previous.len() == 1 && ordered.len() > 1).then_some(previous[0])
                });
                let candidates = ordered
                    .into_iter()
                    .map(|index| {
                        let entry = &entries[index];
                        let define = primary_group_of[&index] == *name;
                        if define {
                            group_of.insert(entry.method as *const MethodMeta, position);
                        }
                        Candidate {
                            interface: entry.interface,
                            method: entry.method,
                            attribute: attribute_of[&index].clone(),
                            define,
                            legacy_preservation: legacy_index.and_then(|legacy| {
                                preservation(legacy, index)
                                    .expect("unknown legacy overlap must retain ABI grouping")
                            }),
                        }
                    })
                    .collect::<Vec<_>>();
                let legacy_fallback = legacy_index.map(|index| LegacyFallback {
                    method: entries[index].method,
                    attribute: attribute_of[&index].clone(),
                });
                plan_groups.push(MethodGroup {
                    name: name.clone(),
                    candidates,
                    legacy_fallback,
                });
            }
            let previous_attributes = previous_groups[scope]
                .iter()
                .flat_map(|(name, members)| previous_attributes(name, members))
                .map(|(index, attribute)| (entries[index].method as *const MethodMeta, attribute))
                .collect();
            let aliases = existing[scope]
                .iter()
                .filter(|(name, _)| !groups[scope].contains_key(*name))
                .map(|(name, previous_key)| {
                    let previous_members = &previous_groups[scope][previous_key];
                    // A former standalone method has no dispatch guards; bind
                    // its name to the exact implementation it called.
                    let target = if previous_members.len() == 1 {
                        attribute_of[&previous_members[0]].clone()
                    } else {
                        let expected = reachable(previous_members);
                        let entry = &entries[expected[0]];
                        plan_groups[group_of[&(entry.method as *const MethodMeta)]]
                            .name
                            .clone()
                    };
                    let dispatcher = (previous_members.len() > 1)
                        .then(|| {
                            let target_group =
                                plan_groups.iter().find(|group| group.name == target)?;
                            let old_methods = previous_members
                                .iter()
                                .map(|&index| entries[index].method as *const MethodMeta)
                                .collect::<HashSet<_>>();
                            let needs_exact_dispatcher = previous_members.iter().any(|&index| {
                                let method = entries[index].method;
                                let Some(position) = target_group
                                    .candidates
                                    .iter()
                                    .position(|candidate| std::ptr::eq(candidate.method, method))
                                else {
                                    return false;
                                };
                                target_group.candidates[..position].iter().any(|candidate| {
                                    !old_methods.contains(&(candidate.method as *const MethodMeta))
                                        && equivalent_overloads(candidate.method, method)
                                })
                            });
                            needs_exact_dispatcher.then(|| MethodGroup {
                                name: name.clone(),
                                candidates: dispatch_order(previous_members)
                                    .into_iter()
                                    .map(|index| Candidate {
                                        interface: entries[index].interface,
                                        method: entries[index].method,
                                        attribute: attribute_of[&index].clone(),
                                        define: false,
                                        legacy_preservation: None,
                                    })
                                    .collect(),
                                legacy_fallback: None,
                            })
                        })
                        .flatten();
                    // Stubs keep the signatures each name declared before.
                    let signatures = if name == previous_key {
                        dispatch_order(previous_members)
                    } else {
                        previous_members
                            .iter()
                            .copied()
                            .filter(|&index| &entries[index].abi == name)
                            .collect()
                    };
                    Alias {
                        name: name.clone(),
                        target,
                        dispatcher,
                        signatures: signatures
                            .into_iter()
                            .map(|index| entries[index].method)
                            .collect(),
                    }
                })
                .collect::<Vec<_>>();
            let mut defined_names = plan_groups
                .iter()
                .flat_map(|group| {
                    std::iter::once(group.name.clone()).chain(
                        group
                            .candidates
                            .iter()
                            .map(|candidate| candidate.attribute.clone()),
                    )
                })
                .chain(aliases.iter().map(|alias| alias.name.clone()))
                .collect::<HashSet<_>>();
            for method in scopes[scope]
                .iter()
                .flat_map(|interface| &interface.methods)
            {
                insert_accessor_names(method, scopes.len() > 1 && scope == 0, &mut defined_names);
            }
            ScopePlan {
                groups: plan_groups,
                group_of,
                aliases,
                previous_attributes,
                defined_names,
                collection_helpers: CollectionHelperPlan::default(),
                closable_helpers: ClosableHelperPlan::default(),
                #[cfg(test)]
                fallbacks: fallback
                    .iter()
                    .filter(|(fallback_scope, key)| {
                        *fallback_scope == scope
                            && entries.iter().any(|entry| {
                                entry.scope == scope
                                    && &entry.clr_key == key
                                    && &entry.abi_key != key
                            })
                    })
                    .map(|(_, key)| key.clone())
                    .collect(),
            }
        })
        .collect()
}

fn outputs(method: &MethodMeta) -> Vec<&TypeMeta> {
    method
        .params
        .iter()
        .filter(|param| param.direction == ParamDirection::Out)
        .map(|param| &param.typ)
        .chain(method.return_type.as_ref())
        .collect()
}

/// Overloads that bind and behave identically, such as the same projected
/// method on two interfaces (`INumberFormatter.FormatInt` and `INumberFormatter2.FormatInt`).
fn equivalent_overloads(left: &MethodMeta, right: &MethodMeta) -> bool {
    let left_params = get_in_params(left);
    let right_params = get_in_params(right);
    left_params.len() == right_params.len()
        && left_params.iter().zip(&right_params).all(|(left, right)| {
            to_snake_case(&left.name) == to_snake_case(&right.name) && left.typ == right.typ
        })
        && outputs(left) == outputs(right)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardDomain {
    Bool,
    Number,
    Enum,
    Text,
    Guid,
    DateTime,
    TimeSpan,
    Struct,
    Sequence,
    Collection,
    Object,
}

fn guard_domain(typ: &TypeMeta) -> GuardDomain {
    match typ {
        TypeMeta::Bool => GuardDomain::Bool,
        TypeMeta::I8
        | TypeMeta::U8
        | TypeMeta::I16
        | TypeMeta::U16
        | TypeMeta::I32
        | TypeMeta::U32
        | TypeMeta::I64
        | TypeMeta::U64
        | TypeMeta::F32
        | TypeMeta::F64 => GuardDomain::Number,
        TypeMeta::Enum { .. } => GuardDomain::Enum,
        TypeMeta::Char16 | TypeMeta::String => GuardDomain::Text,
        TypeMeta::Guid => GuardDomain::Guid,
        typ if foundation_type(typ) == Some(FoundationType::DateTime) => GuardDomain::DateTime,
        typ if foundation_type(typ) == Some(FoundationType::TimeSpan) => GuardDomain::TimeSpan,
        TypeMeta::Struct { .. } => GuardDomain::Struct,
        TypeMeta::Array(_) => GuardDomain::Sequence,
        typ if type_kind(typ).is_some() => GuardDomain::Collection,
        TypeMeta::Object
        | TypeMeta::Interface { .. }
        | TypeMeta::RuntimeClass { .. }
        | TypeMeta::Delegate { .. }
        | TypeMeta::Parameterized { .. }
        | TypeMeta::AsyncAction
        | TypeMeta::AsyncActionWithProgress(_)
        | TypeMeta::AsyncOperation(_)
        | TypeMeta::AsyncOperationWithProgress(_, _) => GuardDomain::Object,
    }
}

/// Whether one value could satisfy the dispatch guards of both parameter types.
///
/// Conservative: returns `true` unless the guards are provably disjoint. Enums
/// may use an integer guard when their type is not projected, and projected
/// objects are sequences or collections when they wrap WinRT collections.
fn guard_types_may_overlap(left: &TypeMeta, right: &TypeMeta) -> bool {
    if left == right {
        return true;
    }
    match (ireference_inner_type(left), ireference_inner_type(right)) {
        (Some(_), Some(_)) => return true,
        (Some(inner), None) => return guard_types_may_overlap(inner, right),
        (None, Some(inner)) => return guard_types_may_overlap(left, inner),
        (None, None) => {}
    }
    use GuardDomain::*;
    match (guard_domain(left), guard_domain(right)) {
        (Struct, Struct) => false,
        (left, right) if left == right => true,
        (Number, Enum) | (Enum, Number) => true,
        (Sequence | Collection | Object, Sequence | Collection | Object) => true,
        _ => false,
    }
}

/// Whether some positional call could satisfy the guards of both overloads.
fn overloads_may_overlap(left: &MethodMeta, right: &MethodMeta) -> bool {
    let left_params = get_in_params(left);
    let right_params = get_in_params(right);
    left_params.len() == right_params.len()
        && left_params
            .iter()
            .zip(&right_params)
            .all(|(left, right)| guard_types_may_overlap(&left.typ, &right.typ))
}

pub(crate) fn cmp_python_dispatch_methods(left: &MethodMeta, right: &MethodMeta) -> Ordering {
    cmp_python_dispatch_params(&get_in_params(left), &get_in_params(right))
        .then_with(|| left.raw_name.cmp(&right.raw_name))
        .then_with(|| left.name.cmp(&right.name))
        .then_with(|| left.vtable_index.cmp(&right.vtable_index))
}

pub(crate) fn cmp_python_dispatch_params(left: &[&ParamMeta], right: &[&ParamMeta]) -> Ordering {
    let sort_key = |params: &[&ParamMeta]| {
        params
            .iter()
            .map(|param| py_dispatch_type_sort_key(&param.typ))
            .collect::<Vec<_>>()
    };
    sort_key(left).cmp(&sort_key(right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{ParamDirection, ParamMeta};
    use crate::types::TypeMeta;

    fn method(name: &str, vtable_index: usize, typ: TypeMeta) -> MethodMeta {
        overload(name, name, vtable_index, &[("value", typ)])
    }

    fn overload(
        name: &str,
        raw_name: &str,
        vtable_index: usize,
        params: &[(&str, TypeMeta)],
    ) -> MethodMeta {
        MethodMeta {
            name: name.into(),
            raw_name: raw_name.into(),
            vtable_index,
            params: params
                .iter()
                .map(|(name, typ)| ParamMeta {
                    name: (*name).into(),
                    typ: typ.clone(),
                    direction: ParamDirection::In,
                })
                .collect(),
            return_type: Some(TypeMeta::String),
            ..Default::default()
        }
    }

    fn interface_type(name: &str) -> TypeMeta {
        TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: name.into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        }
    }

    fn enumeration(name: &str) -> TypeMeta {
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

    fn interface(name: &str, methods: Vec<MethodMeta>) -> InterfaceMeta {
        InterfaceMeta {
            name: name.into(),
            namespace: "Contoso".into(),
            methods,
            ..Default::default()
        }
    }

    #[test]
    fn mixins_only_delegate_complete_unambiguous_instance_members_in_required_order() {
        let getter = |name: &str, slot| MethodMeta {
            is_property_getter: true,
            return_type: Some(TypeMeta::I32),
            ..overload(name, name, slot, &[])
        };
        let setter = |name: &str, slot| MethodMeta {
            is_property_setter: true,
            ..method(name, slot, TypeMeta::I32)
        };
        let mut primary = interface(
            "IDefault",
            vec![getter("get_Own", 6), getter("get_Split", 7)],
        );
        primary.iid = "primary".into();
        let mut first = interface(
            "IZ",
            vec![
                setter("put_Split", 6),
                getter("get_Paired", 7),
                setter("put_Paired", 8),
                method("Read", 9, TypeMeta::I32),
                MethodMeta {
                    is_event_add: true,
                    ..method("add_Changed", 10, TypeMeta::Object)
                },
                MethodMeta {
                    is_event_remove: true,
                    ..method("remove_Changed", 11, TypeMeta::I64)
                },
                getter("get_Shadowed", 12),
                MethodMeta {
                    return_type: Some(TypeMeta::RuntimeClass {
                        namespace: "Contoso".into(),
                        name: "Widget".into(),
                        default_interface: None,
                    }),
                    ..overload("Clone", "Clone", 13, &[])
                },
            ],
        );
        first.iid = "first".into();
        let mut second = interface(
            "IA",
            vec![
                method("Read", 6, TypeMeta::String),
                getter("get_Shadowed", 7),
                method("Write", 8, TypeMeta::String),
            ],
        );
        second.iid = "second".into();
        let mut overrides = interface("IWidgetOverrides", vec![method("Render", 6, TypeMeta::I32)]);
        overrides.iid = "overridable".into();
        let mut closable = interface("IClosable", vec![overload("Close", "Close", 6, &[])]);
        closable.iid = ICLOSABLE_IID.into();
        let mut stringable = interface(
            "IStringable",
            vec![overload("ToString", "ToString", 6, &[])],
        );
        stringable.iid = ISTRINGABLE_IID.into();
        let class = ClassMeta {
            name: "Widget".into(),
            namespace: "Contoso".into(),
            default_interface: Some(primary),
            required_interfaces: vec![
                first,
                second,
                overrides.clone(),
                closable,
                stringable,
                collection_interface(true),
            ],
            overridable_interfaces: vec![overrides],
            ..Default::default()
        };
        let mut context = PythonProjectionContext::packaged(
            class.all_interfaces().map(InterfaceMeta::type_identity),
        )
        .unwrap();
        context.register_interface_mixins(class.all_interfaces());
        let shared = class.all_interfaces().map(|i| i.iid.clone()).collect();
        let plan = ClassMemberPlan::new(&class, &context);
        let mixins = plan.mixins(&class, &context, &shared);
        assert_eq!(mixins.sources.len(), 2);
        assert_eq!(
            mixins.sources[0].0,
            context.implementation_module_for_interface(&class.required_interfaces[0])
        );
        assert_eq!(
            mixins.sources[0].1,
            [
                "paired",
                "on_changed",
                "off_changed",
                "subscribe_changed",
                "once_changed"
            ]
        );
        assert_eq!(mixins.sources[1].1, ["write"]);
        assert_eq!(mixins.delegated.len(), 5);
    }

    /// Owned view of a scope plan for assertions.
    #[derive(Debug, Default, PartialEq)]
    struct Planned {
        /// `(ABI name, vtable) -> (group name, attribute)`.
        methods: BTreeMap<(String, usize), (String, String)>,
        aliases: Vec<(String, String)>,
        fallbacks: Vec<String>,
        legacy_fallbacks: BTreeMap<String, (String, usize, String)>,
    }

    impl Planned {
        fn group(&self, name: &str, vtable_index: usize) -> &str {
            &self.methods[&(name.to_string(), vtable_index)].0
        }

        fn attribute(&self, name: &str, vtable_index: usize) -> &str {
            &self.methods[&(name.to_string(), vtable_index)].1
        }
    }

    fn summarize(plan: &ScopePlan<'_>) -> Planned {
        Planned {
            methods: plan
                .groups
                .iter()
                .flat_map(|group| {
                    group.candidates.iter().map(|candidate| {
                        (
                            (candidate.method.name.clone(), candidate.method.vtable_index),
                            (group.name.clone(), candidate.attribute.clone()),
                        )
                    })
                })
                .collect(),
            aliases: plan
                .aliases()
                .iter()
                .map(|alias| (alias.name.clone(), alias.target.clone()))
                .collect(),
            fallbacks: plan.fallbacks().to_vec(),
            legacy_fallbacks: plan
                .groups
                .iter()
                .filter_map(|group| {
                    group.legacy_fallback.as_ref().map(|fallback| {
                        (
                            group.name.clone(),
                            (
                                fallback.method.name.clone(),
                                fallback.method.vtable_index,
                                fallback.attribute.clone(),
                            ),
                        )
                    })
                })
                .collect(),
        }
    }

    fn plan_scope(methods: Vec<MethodMeta>, reserved: &[&str]) -> Planned {
        let widget = interface("IWidget", methods);
        let reserved = reserved.iter().map(|name| name.to_string()).collect();
        summarize(&plan_scopes(&[vec![&widget]], &reserved)[0])
    }

    fn aliases(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, target)| (name.to_string(), target.to_string()))
            .collect()
    }

    fn collection_interface(mapping: bool) -> InterfaceMeta {
        InterfaceMeta {
            namespace: "Windows.Foundation.Collections".into(),
            name: if mapping {
                "IMap_String_Object"
            } else {
                "IVector_Object"
            }
            .into(),
            generic_piid: Some(
                if mapping {
                    super::super::collections::IMAP_PIID
                } else {
                    super::super::collections::IVECTOR_PIID
                }
                .into(),
            ),
            generic_args: if mapping {
                vec![TypeMeta::String, TypeMeta::Object]
            } else {
                vec![TypeMeta::Object]
            },
            ..Default::default()
        }
    }

    fn helper_available(helpers: CollectionHelperPlan, name: &str) -> bool {
        match name {
            "update" => helpers.update,
            "setdefault" => helpers.setdefault,
            "get" => helpers.get,
            "pop" => helpers.pop,
            "extend" => helpers.extend,
            "__iadd__" => helpers.iadd,
            _ => panic!("unknown collection helper"),
        }
    }

    #[test]
    fn collection_helpers_yield_to_methods_statics_properties_and_compatibility_aliases() {
        for (mapping, abi, name) in [
            (true, "Update", "update"),
            (true, "Setdefault", "setdefault"),
            (true, "Get", "get"),
            (true, "Pop", "pop"),
            (false, "Extend", "extend"),
        ] {
            for owner in [
                "method",
                "overloads",
                "static",
                "property",
                "setter",
                "alias",
                "static_alias",
            ] {
                let mut collection = collection_interface(mapping);
                if mapping {
                    collection.generic_args[0] = TypeMeta::Object;
                }
                let mut native = method(abi, 6, TypeMeta::I32);
                let mut methods = Vec::new();
                match owner {
                    "property" => {
                        native.name = format!("get_{abi}");
                        native.raw_name = native.name.clone();
                        native.is_property_getter = true;
                        native.params.clear();
                    }
                    "setter" => {
                        native.name = format!("put_{abi}");
                        native.raw_name = native.name.clone();
                        native.is_property_setter = true;
                    }
                    "alias" | "static_alias" => native.raw_name = "Transform".into(),
                    "overloads" => methods.push(method(&format!("{abi}2"), 7, TypeMeta::String)),
                    _ => {}
                }
                methods.insert(0, native);
                let native_iface = interface("INative", methods);
                let class = ClassMeta {
                    namespace: "Microsoft.UI.Xaml".into(),
                    name: "ResourceDictionary".into(),
                    full_name: "Microsoft.UI.Xaml.ResourceDictionary".into(),
                    default_interface: Some(collection.clone()),
                    required_interfaces: if owner.starts_with("static") {
                        vec![]
                    } else {
                        vec![native_iface.clone()]
                    },
                    static_interfaces: if owner.starts_with("static") {
                        vec![native_iface]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                };
                let plan = ClassMemberPlan::new(&class, &PythonProjectionContext::default());
                assert!(
                    !helper_available(plan.instance.collection_helpers, name),
                    "{name} overwrote {owner}"
                );
                if name == "extend" {
                    assert!(!plan.instance.collection_helpers.iadd, "{owner}");
                }
                if owner == "alias" || owner == "static_alias" {
                    let aliases = if owner == "static_alias" {
                        &plan.statics.aliases
                    } else {
                        &plan.instance.aliases
                    };
                    assert!(aliases.iter().any(|alias| alias.name == name));
                }
                let peer = if mapping { "update" } else { "extend" };
                if peer != name {
                    assert!(
                        helper_available(plan.instance.collection_helpers, peer),
                        "{owner}"
                    );
                }
                let context = PythonProjectionContext::default();
                let source =
                    super::super::generator::generate_class(&context, &class, &HashSet::new());
                let stub =
                    super::super::stubs::generate_class_stub(&context, &class, &HashSet::new());
                let body = |code: &str, marker: &str| {
                    let body = code
                        .split_once(marker)
                        .expect("generated collection declaration")
                        .1;
                    body.split_once("\nclass ")
                        .map_or(body, |(body, _)| body)
                        .to_string()
                };
                for code in [
                    body(&source, "\nclass ResourceDictionary("),
                    body(&stub, "\nclass ResourceDictionary("),
                    body(&stub, "\nclass ResourceDictionaryLike("),
                ] {
                    let helper_signature = match name {
                        "update" => "def update(self, other:",
                        "setdefault" => "def setdefault(self, key:",
                        "get" => "def get(self, key:",
                        "pop" => "def pop(self, key:",
                        "extend" => "def extend(self, values:",
                        _ => unreachable!(),
                    };
                    assert!(!code.contains(helper_signature), "{owner}: {code}");
                    if name == "extend" {
                        assert!(!code.contains("def __iadd__("), "{owner}: {code}");
                    }
                }
            }
        }
    }

    #[test]
    fn interface_helpers_share_the_final_member_namespace_without_renaming_native_entries() {
        for (mapping, abi, name) in [
            (true, "Update", "update"),
            (true, "Setdefault", "setdefault"),
            (false, "Extend", "extend"),
        ] {
            let mut iface = collection_interface(mapping);
            let context = PythonProjectionContext::default();
            assert!(helper_available(
                interface_member_plan(&iface, &context).collection_helpers,
                name
            ));
            let mut native = method(abi, 6, TypeMeta::I32);
            native.raw_name = "Transform".into();
            iface.methods.push(native);
            let plan = interface_member_plan(&iface, &context);
            assert!(!helper_available(plan.collection_helpers, name));
            assert_eq!(plan.aliases[0].name, name);
            assert_eq!(plan.aliases[0].target, "transform");
            let source = super::super::generator::generate_interface(&context, &iface);
            let stub = super::super::stubs::generate_interface_stub(&context, &iface);
            assert!(source.contains(&format!("    {name} = transform\n")));
            assert!(!source.contains(&format!("def {name}(self,")));
            assert_eq!(stub.matches(&format!("def {name}(")).count(), 1);
            assert!(!stub.contains(&format!("def {name}(self, other:")));
        }
    }

    #[test]
    fn metadata_iadd_names_keep_their_established_normalization() {
        assert_eq!(to_snake_case("__iadd__"), "iadd__");
        for owner in ["method", "static", "property", "alias"] {
            let mut native = method("__iadd__", 6, TypeMeta::I32);
            if owner == "property" {
                native.name = "get___iadd__".into();
                native.is_property_getter = true;
                native.params.clear();
            } else if owner == "alias" {
                native.raw_name = "Transform".into();
            }
            let native_iface = interface("INative", vec![native]);
            let class = ClassMeta {
                default_interface: Some(collection_interface(false)),
                required_interfaces: if owner == "static" {
                    vec![]
                } else {
                    vec![native_iface.clone()]
                },
                static_interfaces: if owner == "static" {
                    vec![native_iface]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            let plan = ClassMemberPlan::new(&class, &PythonProjectionContext::default());
            assert!(plan.instance.collection_helpers.iadd, "{owner}");
            let names = if owner == "static" {
                &plan.statics.defined_names
            } else {
                &plan.instance.defined_names
            };
            assert!(names.contains("iadd__"), "{owner}");
            assert!(!names.contains("__iadd__"), "{owner}");
        }
        let names = HashSet::from(["__iadd__".to_string()]);
        let helpers = CollectionHelperPlan::new(Some(&collection_interface(false)), &names);
        assert!(helpers.extend && !helpers.iadd);
    }

    #[test]
    fn static_property_getters_do_not_claim_the_instance_helper_name() {
        let mut getter = method("get_Update", 6, TypeMeta::I32);
        getter.is_property_getter = true;
        getter.params.clear();
        let class = ClassMeta {
            default_interface: Some(collection_interface(true)),
            static_interfaces: vec![interface("IStatics", vec![getter])],
            ..Default::default()
        };
        let plan = ClassMemberPlan::new(&class, &PythonProjectionContext::default());
        assert!(plan.instance.collection_helpers.update);
        assert!(plan.statics.defined_names.contains("get_update"));
        assert!(!plan.statics.defined_names.contains("update"));
    }

    #[test]
    fn python_numeric_overload_method_cmp_prefers_narrower_and_signed_ranges() {
        let i8 = method("Read", 6, TypeMeta::I8);
        let u8 = method("Read2", 7, TypeMeta::U8);
        let i16 = method("Read3", 8, TypeMeta::I16);

        assert_eq!(cmp_python_dispatch_methods(&i8, &i16), Ordering::Less);
        assert_eq!(cmp_python_dispatch_methods(&i8, &u8), Ordering::Less);
    }

    #[test]
    fn python_numeric_overload_method_cmp_prefers_char16_integer_and_f64() {
        let char16 = method("Pick", 6, TypeMeta::Char16);
        let string = method("Pick2", 7, TypeMeta::String);
        let int = method("Pick3", 8, TypeMeta::I32);
        let f64 = method("Pick4", 9, TypeMeta::F64);
        let f32 = method("Pick5", 10, TypeMeta::F32);

        assert_eq!(
            cmp_python_dispatch_methods(&char16, &string),
            Ordering::Less
        );
        assert_eq!(cmp_python_dispatch_methods(&int, &f64), Ordering::Less);
        assert_eq!(cmp_python_dispatch_methods(&f64, &f32), Ordering::Less);
    }

    #[test]
    fn python_overload_suffixes_merge_only_when_base_method_exists() {
        let planned = plan_scope(
            vec![
                method("CreateFileAsync", 6, TypeMeta::String),
                method("CreateFileAsyncOverloadDefaultOptions", 7, TypeMeta::String),
                method("RunEventLoopWithOptions", 8, TypeMeta::String),
            ],
            &[],
        );

        assert_eq!(planned.group("CreateFileAsync", 6), "create_file_async");
        assert_eq!(
            planned.group("CreateFileAsyncOverloadDefaultOptions", 7),
            "create_file_async"
        );
        assert_eq!(
            planned.group("RunEventLoopWithOptions", 8),
            "run_event_loop_with_options"
        );
        assert_eq!(
            planned.aliases,
            aliases(&[(
                "create_file_async_overload_default_options",
                "create_file_async"
            )]),
            "a former alias keeps aliasing the dispatcher"
        );
    }

    #[test]
    fn plan_orders_candidates_for_dispatch_and_names_private_overloads() {
        let first = interface("IFirst", vec![method("Register", 6, TypeMeta::String)]);
        let second = interface("ISecond", vec![method("Register", 6, TypeMeta::I32)]);
        let registered = summarize(&plan_scopes(&[vec![&first, &second]], &HashSet::new())[0]);
        let values = registered.methods.values().collect::<Vec<_>>();
        assert_eq!(
            values.len(),
            1,
            "same ABI slot on two interfaces: {registered:?}"
        );

        let plans = plan_scopes(&[vec![&first, &second]], &HashSet::new());
        let group = &plans[0].groups[0];
        let attributes = group
            .candidates
            .iter()
            .map(|candidate| {
                (
                    candidate.method.params[0].typ.clone(),
                    candidate.attribute.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            attributes,
            [
                (TypeMeta::String, "_register_6_0"),
                (TypeMeta::I32, "_register_6_1"),
            ]
        );

        let read = plan_scope(
            vec![
                method("Read2", 7, TypeMeta::F64),
                method("Read", 6, TypeMeta::I8),
            ],
            &[],
        );
        assert_eq!(read.group("Read2", 7), "read");
        assert_eq!(read.attribute("Read", 6), "_read_6");
        assert_eq!(read.attribute("Read2", 7), "_read_7");
    }

    #[test]
    fn clr_name_groups_overloads_without_a_documented_python_name() {
        let folder = interface_type("IStorageFolder");
        let planned = plan_scope(
            vec![
                overload(
                    "CopyOverloadDefaultNameAndOptions",
                    "CopyAsync",
                    8,
                    &[("destination_folder", folder.clone())],
                ),
                overload(
                    "CopyOverloadDefaultOptions",
                    "CopyAsync",
                    9,
                    &[
                        ("destination_folder", folder.clone()),
                        ("desired_new_name", TypeMeta::String),
                    ],
                ),
                overload(
                    "CopyOverload",
                    "CopyAsync",
                    10,
                    &[
                        ("destination_folder", folder),
                        ("desired_new_name", TypeMeta::String),
                        ("option", enumeration("NameCollisionOption")),
                    ],
                ),
            ],
            &[],
        );

        for vtable_index in 8..=10 {
            let name = [
                "CopyOverloadDefaultNameAndOptions",
                "CopyOverloadDefaultOptions",
                "CopyOverload",
            ][vtable_index - 8];
            assert_eq!(planned.group(name, vtable_index), "copy_async");
        }
        assert_eq!(
            planned.aliases,
            aliases(&[
                ("copy_overload", "_copy_async_10"),
                ("copy_overload_default_name_and_options", "_copy_async_8"),
                ("copy_overload_default_options", "_copy_async_9"),
            ]),
            "former standalone methods alias the exact implementation they called"
        );
        assert!(planned.fallbacks.is_empty());
    }

    #[test]
    fn clr_name_renames_single_overloads_and_keeps_the_abi_name_as_alias() {
        let planned = plan_scope(
            vec![overload(
                "LaunchUriWithDataAsync",
                "LaunchUriAsync",
                8,
                &[("uri", TypeMeta::String)],
            )],
            &[],
        );

        assert_eq!(
            planned.group("LaunchUriWithDataAsync", 8),
            "launch_uri_async"
        );
        assert_eq!(
            planned.attribute("LaunchUriWithDataAsync", 8),
            "launch_uri_async"
        );
        assert_eq!(
            planned.aliases,
            aliases(&[("launch_uri_with_data_async", "launch_uri_async")])
        );
    }

    #[test]
    fn clr_name_keeps_real_methods_that_share_an_overload_name() {
        let format_int = interface(
            "INumberFormatter",
            vec![
                overload("FormatInt", "Format", 6, &[("value", TypeMeta::I64)]),
                overload("FormatUInt", "Format", 7, &[("value", TypeMeta::U64)]),
            ],
        );
        let real = interface(
            "INumberFormatter2",
            vec![
                overload("FormatInt", "FormatInt", 6, &[("value", TypeMeta::I64)]),
                overload("FormatUInt", "FormatUInt", 7, &[("value", TypeMeta::U64)]),
            ],
        );
        let plans = plan_scopes(&[vec![&format_int, &real]], &HashSet::new());
        let planned = summarize(&plans[0]);

        let groups = plans[0]
            .groups
            .iter()
            .map(|group| {
                (
                    group.name.as_str(),
                    group
                        .candidates
                        .iter()
                        .map(|candidate| candidate.interface.name.as_str())
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            groups,
            [
                ("format", vec!["INumberFormatter", "INumberFormatter"]),
                ("format_int", vec!["INumberFormatter", "INumberFormatter2"]),
                (
                    "format_u_int",
                    vec!["INumberFormatter", "INumberFormatter2"]
                ),
            ]
        );
        for (name, canonical_attribute, real_attribute) in [
            ("format_int", "_format_6", "_format_int_6"),
            ("format_u_int", "_format_7", "_format_u_int_7"),
        ] {
            let group = plans[0]
                .groups
                .iter()
                .find(|group| group.name == name)
                .unwrap();
            assert_eq!(
                group
                    .candidates
                    .iter()
                    .map(|candidate| (candidate.attribute.as_str(), candidate.define))
                    .collect::<Vec<_>>(),
                [(canonical_attribute, false), (real_attribute, true)]
            );
        }
        assert!(planned.aliases.is_empty(), "{planned:?}");
        assert!(planned.fallbacks.is_empty(), "{planned:?}");
    }

    #[test]
    fn compatibility_dispatcher_keeps_the_exact_previously_selected_interface() {
        let first = interface(
            "IFirst",
            vec![overload(
                "Pick",
                "Choose",
                6,
                &[("value", TypeMeta::String)],
            )],
        );
        let second = interface(
            "ISecond",
            vec![overload("Pick", "Pick", 6, &[("value", TypeMeta::String)])],
        );
        let plans = plan_scopes(&[vec![&first, &second]], &HashSet::new());
        let choose = plans[0]
            .groups
            .iter()
            .find(|group| group.name == "choose")
            .unwrap();
        let pick = plans[0]
            .groups
            .iter()
            .find(|group| group.name == "pick")
            .unwrap();

        assert_eq!(
            choose
                .candidates
                .iter()
                .map(|candidate| {
                    (
                        candidate.interface.name.as_str(),
                        candidate.attribute.as_str(),
                        candidate.define,
                    )
                })
                .collect::<Vec<_>>(),
            [("IFirst", "_choose_6", true)]
        );
        assert_eq!(
            pick.candidates
                .iter()
                .map(|candidate| {
                    (
                        candidate.interface.name.as_str(),
                        candidate.attribute.as_str(),
                        candidate.define,
                    )
                })
                .collect::<Vec<_>>(),
            [("IFirst", "_choose_6", false), ("ISecond", "_pick_6", true),],
            "pick() must still call IFirst first, while ISecond.Pick remains projected"
        );
    }

    #[test]
    fn compatibility_dispatcher_pins_exact_target_within_a_canonical_group() {
        let first = interface(
            "IFirst",
            vec![overload("Foo", "Foo", 6, &[("value", TypeMeta::String)])],
        );
        let second = interface(
            "ISecond",
            vec![overload("Bar", "Foo", 6, &[("value", TypeMeta::String)])],
        );
        let plans = plan_scopes(&[vec![&first, &second]], &HashSet::new());
        let foo = plans[0]
            .groups
            .iter()
            .find(|group| group.name == "foo")
            .unwrap();

        assert_eq!(
            foo.candidates
                .iter()
                .map(|candidate| candidate.interface.name.as_str())
                .collect::<Vec<_>>(),
            ["IFirst", "ISecond"],
            "Foo must keep the exact IFirst target first even though Bar sorts before Foo"
        );
    }

    #[test]
    fn clr_name_does_not_split_distinct_overloads_of_an_existing_name() {
        // Same shape as INumberFormatter/INumberFormatter2, but the overloads
        // differ (parameter names), so `format_int` must keep reaching both.
        let clr = interface(
            "IFirst",
            vec![
                overload("FormatInt", "Format", 6, &[("value", TypeMeta::I64)]),
                overload("FormatDouble", "Format", 7, &[("value", TypeMeta::F64)]),
            ],
        );
        let abi = interface(
            "ISecond",
            vec![overload(
                "FormatInt",
                "FormatInt",
                6,
                &[("number", TypeMeta::I64)],
            )],
        );
        let plans = plan_scopes(&[vec![&clr, &abi]], &HashSet::new());
        let planned = summarize(&plans[0]);

        assert_eq!(planned.group("FormatDouble", 7), "format_double");
        let format_int = plans[0]
            .groups
            .iter()
            .find(|group| group.name == "format_int")
            .expect("format_int group");
        let interfaces = format_int
            .candidates
            .iter()
            .map(|candidate| candidate.interface.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(interfaces, ["IFirst", "ISecond"], "{planned:?}");
        assert_eq!(planned.fallbacks, ["format"]);
    }

    #[test]
    fn clr_name_grouping_keeps_existing_suffix_merges() {
        let planned = plan_scope(
            vec![
                overload("Read", "Read", 6, &[("value", TypeMeta::String)]),
                overload("Read2", "Read2", 7, &[("value", TypeMeta::I32)]),
                overload("ReadWithHint", "Read", 8, &[("value", TypeMeta::Bool)]),
            ],
            &[],
        );

        assert_eq!(planned.group("Read2", 7), "read");
        assert_eq!(planned.group("ReadWithHint", 8), "read");
        assert_eq!(planned.attribute("Read2", 7), "_read_7");
        assert_eq!(
            planned.aliases,
            aliases(&[("read2", "read"), ("read_with_hint", "_read_8")])
        );
    }

    #[test]
    fn thread_pool_statics_keep_exact_callable_names_and_slots() {
        let handler = TypeMeta::Delegate {
            namespace: "Windows.System.Threading".into(),
            name: "WorkItemHandler".into(),
            iid: "1d1a8b8b-fa66-414f-9cbd-b65fc99d17fa".into(),
        };
        let context = PythonProjectionContext::packaged([handler.type_identity()]).unwrap();
        let enumeration = |name: &str, underlying| TypeMeta::Enum {
            namespace: "Windows.System.Threading".into(),
            name: name.into(),
            underlying: Box::new(underlying),
            members: Vec::new(),
            is_flags: name == "WorkItemOptions",
            doc: None,
            deprecated: None,
        };
        let priority = enumeration("WorkItemPriority", TypeMeta::I32);
        let options = enumeration("WorkItemOptions", TypeMeta::U32);
        let mut methods = vec![
            overload("RunAsync", "RunAsync", 6, &[("handler", handler.clone())]),
            overload(
                "RunWithPriorityAsync",
                "RunAsync",
                7,
                &[("handler", handler.clone()), ("priority", priority.clone())],
            ),
            overload(
                "RunWithPriorityAndOptionsAsync",
                "RunAsync",
                8,
                &[
                    ("handler", handler),
                    ("priority", priority),
                    ("options", options),
                ],
            ),
        ];
        for method in &mut methods {
            method.return_type = Some(TypeMeta::AsyncAction);
        }
        let class = ClassMeta {
            name: "ThreadPool".into(),
            namespace: "Windows.System.Threading".into(),
            full_name: "Windows.System.Threading.ThreadPool".into(),
            static_interfaces: vec![InterfaceMeta {
                name: "IThreadPoolStatics".into(),
                namespace: "Windows.System.Threading".into(),
                iid: "b6bf67dd-84bd-44f8-ac1c-93ebcb9dba91".into(),
                methods,
                ..Default::default()
            }],
            ..Default::default()
        };
        let plan = ClassMemberPlan::new(&class, &context);
        let planned = summarize(&plan.statics);
        for (name, slot, public) in [
            ("RunAsync", 6, "run_async"),
            ("RunWithPriorityAsync", 7, "run_with_priority_async"),
            (
                "RunWithPriorityAndOptionsAsync",
                8,
                "run_with_priority_and_options_async",
            ),
        ] {
            assert_eq!(planned.group(name, slot), public, "{planned:?}");
            assert_eq!(planned.attribute(name, slot), public, "{planned:?}");
            let group = plan
                .statics
                .groups
                .iter()
                .find(|group| group.name == public)
                .unwrap();
            assert_eq!(group.candidates.len(), 1);
            assert!(group.legacy_fallback.is_none());
        }
        assert!(planned.aliases.is_empty(), "{planned:?}");
        assert_eq!(planned.fallbacks, ["run_async"]);

        let mut unrelated = class.clone();
        unrelated.name = "OtherThreadPool".into();
        unrelated.full_name = "Windows.System.Threading.OtherThreadPool".into();
        let unrelated = summarize(&ClassMemberPlan::new(&unrelated, &context).statics);
        assert_eq!(unrelated.group("RunWithPriorityAsync", 7), "run_async");

        let mut other_interface = class.clone();
        other_interface.static_interfaces[0].iid = "11111111-1111-1111-1111-111111111111".into();
        let other_interface = summarize(&ClassMemberPlan::new(&other_interface, &context).statics);
        assert_eq!(
            other_interface.group("RunWithPriorityAsync", 7),
            "run_async"
        );

        let mut raw_name_drift = class.clone();
        raw_name_drift.static_interfaces[0].methods[1].raw_name = "OtherAsync".into();
        assert!(class_abi_name_exceptions(&raw_name_drift).is_empty());
        let raw_name_plan = summarize(&ClassMemberPlan::new(&raw_name_drift, &context).statics);
        assert_eq!(
            raw_name_plan.group("RunWithPriorityAndOptionsAsync", 8),
            "run_async"
        );

        let mut abi_name_drift = class.clone();
        abi_name_drift.static_interfaces[0].methods[1].name = "OtherPriorityAsync".into();
        assert!(class_abi_name_exceptions(&abi_name_drift).is_empty());

        let mut slot_drift = class.clone();
        slot_drift.static_interfaces[0].methods[2].vtable_index = 9;
        assert!(class_abi_name_exceptions(&slot_drift).is_empty());

        let mut order_drift = class.clone();
        order_drift.static_interfaces[0].methods[2]
            .params
            .swap(1, 2);
        assert!(class_abi_name_exceptions(&order_drift).is_empty());

        let mut type_drift = class.clone();
        type_drift.static_interfaces[0].methods[1].params[1].typ = TypeMeta::String;
        assert!(class_abi_name_exceptions(&type_drift).is_empty());

        let mut return_drift = class.clone();
        return_drift.static_interfaces[0].methods[2].return_type = Some(TypeMeta::Object);
        assert!(class_abi_name_exceptions(&return_drift).is_empty());
    }

    #[test]
    fn sdk_thread_pool_exception_matches_real_method_metadata() {
        const WINMD: &str =
            r"C:\Program Files (x86)\Windows Kits\10\UnionMetadata\10.0.26100.0\Windows.winmd";
        if !std::path::Path::new(WINMD).is_file() {
            eprintln!("Skipping: Windows.winmd not found");
            return;
        }
        let class = crate::meta::parse_class(WINMD, "Windows.System.Threading", "ThreadPool")
            .unwrap()
            .expect("ThreadPool metadata");
        assert_eq!(
            class_abi_name_exceptions(&class),
            BTreeSet::from([(0, "run_async".to_string())]),
            "{:#?}",
            class.static_interfaces
        );
    }

    #[test]
    fn clr_name_falls_back_when_the_name_is_a_property_or_generated_member() {
        let getter = MethodMeta {
            name: "get_Source".into(),
            raw_name: "get_Source".into(),
            vtable_index: 8,
            return_type: Some(TypeMeta::String),
            is_property_getter: true,
            ..Default::default()
        };
        let mut reserved = HashSet::from(["close".to_string()]);
        insert_accessor_names(&getter, false, &mut reserved);
        let widget = interface(
            "IWidget",
            vec![
                overload("CloseWithStatus", "Close", 6, &[("code", TypeMeta::U16)]),
                overload(
                    "SetSourceWithOptions",
                    "Source",
                    7,
                    &[("value", TypeMeta::String)],
                ),
                getter,
            ],
        );
        let plans = plan_scopes(&[vec![&widget]], &reserved);
        let planned = summarize(&plans[0]);

        assert_eq!(planned.group("CloseWithStatus", 6), "close_with_status");
        assert_eq!(
            planned.group("SetSourceWithOptions", 7),
            "set_source_with_options"
        );
        assert!(planned.aliases.is_empty());
        assert_eq!(planned.fallbacks, ["close", "source"]);
        let members = plans[0].members(widget.methods.iter().map(|method| (&widget, method)));
        assert!(
            matches!(members[2], PlannedMember::Accessor(_, method) if method.name == "get_Source")
        );
    }

    #[test]
    fn clr_name_falls_back_when_the_other_scope_owns_the_name() {
        let statics = interface(
            "IWidgetStatics",
            vec![
                overload("CopyFromAsync", "CopyAsync", 7, &[("value", TypeMeta::I32)]),
                overload("MergeWith", "Merge", 8, &[("value", TypeMeta::I32)]),
            ],
        );
        let instance = interface(
            "IWidget",
            vec![
                overload("CopyAsync", "CopyAsync", 6, &[("value", TypeMeta::String)]),
                overload("Merge", "Merge", 9, &[("value", TypeMeta::String)]),
            ],
        );
        let plans = plan_scopes(&[vec![&statics], vec![&instance]], &HashSet::new());
        let static_plan = summarize(&plans[0]);
        let instance_plan = summarize(&plans[1]);

        assert_eq!(static_plan.group("CopyFromAsync", 7), "copy_from_async");
        assert_eq!(static_plan.group("MergeWith", 8), "merge_with");
        assert_eq!(instance_plan.group("CopyAsync", 6), "copy_async");
        assert_eq!(instance_plan.group("Merge", 9), "merge");
        assert_eq!(static_plan.fallbacks, ["copy_async", "merge"]);
        assert!(static_plan.aliases.is_empty());
    }

    #[test]
    fn clr_name_falls_back_when_an_existing_name_would_change_meaning() {
        // `CreateUpdater()` is an overload name of `CreateUpdaterForUser`, while
        // `CreateUpdater(String)` is named `CreateUpdaterWithId`.
        let planned = plan_scope(
            vec![
                overload("CreateUpdater", "CreateUpdaterForUser", 6, &[]),
                overload(
                    "CreateUpdaterWithId",
                    "CreateUpdater",
                    7,
                    &[("id", TypeMeta::String)],
                ),
            ],
            &[],
        );

        assert_eq!(planned.group("CreateUpdater", 6), "create_updater_for_user");
        assert_eq!(
            planned.group("CreateUpdaterWithId", 7),
            "create_updater_with_id"
        );
        assert_eq!(
            planned.aliases,
            aliases(&[("create_updater", "create_updater_for_user")])
        );
        assert_eq!(planned.fallbacks, ["create_updater"]);
    }

    #[test]
    fn clr_name_preserves_safe_overlaps_and_falls_back_for_unknown_ones() {
        let by_interface = overload("Show", "Show", 6, &[("target", interface_type("ITarget"))]);
        let by_text = overload(
            "ShowText",
            "Show",
            8,
            &[("target", TypeMeta::String), ("mode", TypeMeta::I32)],
        );
        let planned = plan_scope(
            vec![
                by_interface.clone(),
                overload("ShowObject", "Show", 7, &[("target", TypeMeta::Object)]),
                by_text.clone(),
            ],
            &[],
        );
        assert_eq!(planned.group("Show", 6), "show");
        assert_eq!(planned.group("ShowObject", 7), "show");
        assert_eq!(planned.group("ShowText", 8), "show");
        assert_eq!(
            planned.aliases,
            aliases(&[("show_object", "_show_7"), ("show_text", "_show_8")])
        );
        assert!(planned.fallbacks.is_empty());

        let planned = plan_scope(
            vec![
                by_interface,
                overload("ShowKind", "Show", 9, &[("target", enumeration("Kind"))]),
                by_text,
            ],
            &[],
        );
        assert_eq!(planned.group("ShowKind", 9), "show_kind");
        assert_eq!(planned.group("ShowText", 8), "show_text");
        assert!(planned.aliases.is_empty());
        assert_eq!(planned.fallbacks, ["show"]);
        assert!(planned.legacy_fallbacks.is_empty());

        let planned = plan_scope(
            vec![
                overload(
                    "Load",
                    "Load",
                    6,
                    &[("values", TypeMeta::Array(Box::new(TypeMeta::I32)))],
                ),
                overload("LoadObject", "Load", 7, &[("values", TypeMeta::Object)]),
            ],
            &[],
        );
        assert_eq!(planned.group("Load", 6), "load");
        assert_eq!(planned.group("LoadObject", 7), "load_object");
        assert_eq!(planned.fallbacks, ["load"]);
    }

    #[test]
    fn former_dispatchers_alias_the_dispatcher_that_owns_their_overloads() {
        let planned = plan_scope(
            vec![
                overload(
                    "TryUpdatePosition",
                    "TryUpdatePosition",
                    6,
                    &[("value", TypeMeta::F32)],
                ),
                overload(
                    "TryUpdatePositionWithOption",
                    "TryUpdatePosition",
                    7,
                    &[
                        ("value", TypeMeta::F32),
                        ("option", enumeration("Clamping")),
                    ],
                ),
                overload(
                    "TryUpdatePositionWithOption",
                    "TryUpdatePosition",
                    8,
                    &[
                        ("value", TypeMeta::F32),
                        ("option", enumeration("Clamping")),
                        ("update", enumeration("Update")),
                    ],
                ),
            ],
            &[],
        );

        assert_eq!(
            planned.group("TryUpdatePositionWithOption", 8),
            "try_update_position"
        );
        assert_eq!(
            planned.aliases,
            aliases(&[("try_update_position_with_option", "try_update_position")])
        );
    }

    #[test]
    fn former_dispatcher_keeps_exact_candidates_when_canonical_target_has_a_foreign_equivalent() {
        let canonical = interface(
            "ICanonical",
            vec![overload("Foo", "Foo", 6, &[("value", TypeMeta::String)])],
        );
        let legacy_text = interface(
            "ILegacyText",
            vec![overload(
                "FooVersion",
                "Foo",
                6,
                &[("value", TypeMeta::String)],
            )],
        );
        let legacy_int = interface(
            "ILegacyInt",
            vec![overload(
                "FooVersion",
                "Foo",
                6,
                &[("value", TypeMeta::I32)],
            )],
        );
        let plans = plan_scopes(
            &[vec![&canonical, &legacy_text, &legacy_int]],
            &HashSet::new(),
        );
        let alias = plans[0]
            .aliases()
            .iter()
            .find(|alias| alias.name == "foo_version")
            .unwrap();
        assert_eq!(alias.target, "foo");
        assert_eq!(
            alias
                .dispatcher
                .as_ref()
                .unwrap()
                .candidates
                .iter()
                .map(|candidate| candidate.interface.name.as_str())
                .collect::<Vec<_>>(),
            ["ILegacyText", "ILegacyInt"]
        );
    }

    #[test]
    fn legacy_conversion_shadows_require_the_complete_parameter_shape() {
        let context = PythonProjectionContext::default();
        let old_enum = overload(
            "Open",
            "Open",
            6,
            &[("mode", enumeration("Mode")), ("label", TypeMeta::String)],
        );
        let overlapping = overload(
            "OpenText",
            "Open",
            7,
            &[("mode", TypeMeta::String), ("label", TypeMeta::String)],
        );
        let nonoverlapping = overload(
            "OpenFlag",
            "Open",
            8,
            &[("mode", TypeMeta::String), ("enabled", TypeMeta::Bool)],
        );

        assert_eq!(
            legacy_guard_overlap(&old_enum, &overlapping, false, &context),
            LegacyGuardOverlap::Preserve(vec![
                LegacyPreservationPredicate::ExactIntConversionRangeOrSubclass {
                    index: 0,
                    exact_types: "(str,)",
                    minimum: i32::MIN as i128,
                    maximum: i32::MAX as i128,
                }
            ])
        );
        assert_eq!(
            legacy_guard_overlap(&old_enum, &nonoverlapping, false, &context),
            LegacyGuardOverlap::Disjoint
        );

        for typ in [
            TypeMeta::I8,
            TypeMeta::U8,
            TypeMeta::I16,
            TypeMeta::U16,
            TypeMeta::I32,
            TypeMeta::U32,
            TypeMeta::I64,
            TypeMeta::U64,
            TypeMeta::F32,
            TypeMeta::F64,
            enumeration("Mode"),
            TypeMeta::Struct {
                namespace: "Windows.Foundation".into(),
                name: "HResult".into(),
                fields: Vec::new(),
            },
        ] {
            let old_numeric = overload("Pick", "Pick", 6, &[("value", typ)]);
            let by_bool = overload("PickBool", "Pick", 7, &[("value", TypeMeta::Bool)]);
            assert_eq!(
                legacy_guard_overlap(&old_numeric, &by_bool, false, &context),
                LegacyGuardOverlap::Preserve(Vec::new())
            );
        }
        let old_char = overload("Pick", "Pick", 6, &[("value", TypeMeta::Char16)]);
        let by_bool = overload("PickBool", "Pick", 7, &[("value", TypeMeta::Bool)]);
        assert_eq!(
            legacy_guard_overlap(&old_char, &by_bool, false, &context),
            LegacyGuardOverlap::Disjoint
        );

        let old_numeric_pair = overload(
            "Pick",
            "Pick",
            6,
            &[("value", TypeMeta::I32), ("label", TypeMeta::String)],
        );
        let bool_other_parameter = overload(
            "PickBool",
            "Pick",
            7,
            &[("value", TypeMeta::Bool), ("enabled", TypeMeta::Bool)],
        );
        let bool_other_arity = overload(
            "PickBool2",
            "Pick",
            8,
            &[
                ("value", TypeMeta::Bool),
                ("label", TypeMeta::String),
                ("enabled", TypeMeta::Bool),
            ],
        );
        assert_eq!(
            legacy_guard_overlap(&old_numeric_pair, &bool_other_parameter, false, &context),
            LegacyGuardOverlap::Disjoint
        );
        assert_eq!(
            legacy_guard_overlap(&old_numeric_pair, &bool_other_arity, false, &context),
            LegacyGuardOverlap::Disjoint
        );

        let old_integer_pair = overload(
            "Pick",
            "Pick",
            6,
            &[("first", TypeMeta::I32), ("second", TypeMeta::I32)],
        );
        let bool_wide = overload(
            "PickBool",
            "Pick",
            7,
            &[("first", TypeMeta::Bool), ("second", TypeMeta::I64)],
        );
        assert_eq!(
            legacy_guard_overlap(&old_integer_pair, &bool_wide, false, &context),
            LegacyGuardOverlap::Preserve(vec![LegacyPreservationPredicate::IntBaseRange {
                index: 1,
                minimum: i32::MIN as i128,
                maximum: i32::MAX as i128,
            }])
        );
    }

    #[test]
    fn interface_conversion_overlap_is_planned_for_strict_and_permissive_tiers() {
        let old_type = TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "IOld".into(),
            iid: "11111111-1111-1111-1111-111111111111".into(),
        };
        let new_type = TypeMeta::Interface {
            namespace: "Contoso".into(),
            name: "INew".into(),
            iid: "22222222-2222-2222-2222-222222222222".into(),
        };
        let context = PythonProjectionContext::standalone([
            old_type.type_identity(),
            new_type.type_identity(),
            enumeration("Mode").type_identity(),
        ])
        .unwrap();
        let old = overload("Use", "Use", 6, &[("value", old_type)]);
        let candidate = overload("UseNew", "Use", 7, &[("value", new_type)]);
        let expected = LegacyGuardOverlap::Preserve(vec![LegacyPreservationPredicate::CanCast {
            index: 0,
            iid: "IID_ARG_Contoso_IOld".into(),
        }]);

        assert_eq!(
            legacy_guard_overlap(&old, &candidate, false, &context),
            expected
        );
        assert_eq!(
            legacy_guard_overlap(&old, &candidate, true, &context),
            expected
        );
        let enum_candidate = overload("UseKind", "Use", 8, &[("value", enumeration("Mode"))]);
        assert_eq!(
            legacy_guard_overlap(&old, &enum_candidate, false, &context),
            expected
        );
    }

    #[test]
    fn previous_attributes_keep_pre_clr_names_for_ordering() {
        let widget = interface(
            "IWidget",
            vec![
                overload("CreateWithName", "Create", 6, &[("name", TypeMeta::String)]),
                overload("Create", "Create", 7, &[]),
            ],
        );
        let plan = &plan_scopes(&[vec![&widget]], &HashSet::new())[0];

        assert_eq!(plan.attribute(&widget.methods[0]), Some("_create_6"));
        assert_eq!(
            plan.previous_attribute(&widget.methods[0]),
            Some("create_with_name")
        );
        assert_eq!(plan.previous_attribute(&widget.methods[1]), Some("create"));
    }

    #[test]
    fn windows_corpus_marks_every_new_dispatcher_with_its_old_standalone_method() {
        use crate::codegen::winrt::python::naming::PythonProjectionContext;
        use crate::meta;
        let winmd = crate::test_metadata::windows_winmd();
        let winmd = winmd.as_str();

        fn assert_scope(interfaces: &[&InterfaceMeta], plan: &ScopePlan<'_>) -> (usize, usize) {
            let methods = interfaces
                .iter()
                .flat_map(|interface| interface.methods.iter())
                .filter(|method| !is_accessor(method))
                .collect::<Vec<_>>();
            let names = methods.iter().map(|method| abi_name(method)).collect();
            let mut previous = BTreeMap::<String, Vec<&MethodMeta>>::new();
            for method in methods {
                previous
                    .entry(suffix_group_key(&abi_name(method), &names))
                    .or_default()
                    .push(method);
            }

            let mut count = 0;
            let mut bool_shadows = 0;
            for group in &plan.groups {
                let Some(methods) = previous.get(&group.name) else {
                    continue;
                };
                if methods.len() != 1 || group.candidates.len() <= 1 {
                    continue;
                }
                let fallback = group.legacy_fallback.as_ref().unwrap_or_else(|| {
                    panic!("{} became a dispatcher without a legacy tier", group.name)
                });
                assert!(
                    std::ptr::eq(fallback.method, methods[0]),
                    "{} legacy tier changed its native method",
                    group.name
                );
                bool_shadows += group
                    .candidates
                    .iter()
                    .filter(|candidate| {
                        candidate.legacy_preservation.is_some()
                            && get_in_params(candidate.method)
                                .iter()
                                .any(|param| param.typ == TypeMeta::Bool)
                    })
                    .count();
                count += 1;
            }
            (count, bool_shadows)
        }

        let namespaces = meta::list_namespaces(winmd);
        let mut identities = BTreeSet::new();
        for namespace in &namespaces {
            identities.extend(
                meta::parse_enums(winmd, namespace)
                    .into_iter()
                    .map(|typ| typ.type_identity()),
            );
            identities.extend(
                meta::parse_interfaces(winmd, namespace)
                    .unwrap()
                    .into_iter()
                    .map(|interface| interface.type_identity()),
            );
            identities.extend(
                meta::parse_namespace(winmd, namespace)
                    .unwrap()
                    .into_iter()
                    .map(|class| {
                        crate::types::TypeIdentity::named(
                            crate::types::TypeIdentityKind::Class,
                            class.namespace,
                            class.name,
                        )
                    }),
            );
        }
        let context = PythonProjectionContext::standalone(identities).unwrap();
        let mut runtime_count = 0;
        let mut all_plan_sites = 0;
        let mut bool_shadows = 0;
        let mut compatibility_fallbacks = BTreeSet::new();
        let mut interface_fallbacks = BTreeSet::new();
        for namespace in namespaces {
            for class in meta::parse_namespace(winmd, &namespace).unwrap() {
                let statics = class
                    .factory_interfaces
                    .iter()
                    .chain(class.static_interfaces.iter())
                    .collect::<Vec<_>>();
                let instance = class_instance_interfaces(&class).collect::<Vec<_>>();
                let plan = ClassMemberPlan::new(&class, &context);
                compatibility_fallbacks.extend(
                    plan.statics
                        .fallbacks()
                        .iter()
                        .chain(plan.instance.fallbacks())
                        .map(|name| format!("{}.{}.{name}", class.namespace, class.name)),
                );

                let static_count = assert_scope(&statics, &plan.statics);
                let instance_count = assert_scope(&instance, &plan.instance);
                let count = static_count.0 + instance_count.0;
                runtime_count += count;
                all_plan_sites += count;
                bool_shadows += static_count.1 + instance_count.1;
                for interface in &class.required_interfaces {
                    let interface_plan = interface_member_plan(interface, &context);
                    interface_fallbacks.extend(interface_plan.fallbacks().iter().map(|name| {
                        format!(
                            "{}.{}[{}].{name}",
                            class.namespace, class.name, interface.name
                        )
                    }));
                    let count = assert_scope(&[interface], &interface_plan);
                    all_plan_sites += count.0;
                    bool_shadows += count.1;
                }
            }
            for interface in meta::parse_interfaces(winmd, &namespace).unwrap() {
                if !interface.is_delegate() {
                    let interface_plan = interface_member_plan(&interface, &context);
                    interface_fallbacks.extend(
                        interface_plan.fallbacks().iter().map(|name| {
                            format!("{}.{}.{name}", interface.namespace, interface.name)
                        }),
                    );
                    let count = assert_scope(&[&interface], &interface_plan);
                    all_plan_sites += count.0;
                    bool_shadows += count.1;
                }
            }
        }

        assert_eq!(runtime_count, 765);
        assert_eq!(all_plan_sites, 896);
        assert_eq!(bool_shadows, 0);
        assert!(interface_fallbacks.is_empty());
        assert_eq!(
            compatibility_fallbacks,
            [
                "Windows.Networking.Sockets.MessageWebSocket.close",
                "Windows.Networking.Sockets.ServerMessageWebSocket.close",
                "Windows.Networking.Sockets.ServerStreamWebSocket.close",
                "Windows.Networking.Sockets.StreamWebSocket.close",
                "Windows.System.Threading.ThreadPool.run_async",
                "Windows.UI.Notifications.TileUpdateManagerForUser.create_tile_updater_for_application",
            ]
            .into_iter()
            .map(str::to_string)
            .collect()
        );
    }
}
