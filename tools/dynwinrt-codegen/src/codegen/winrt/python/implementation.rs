// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Python projection of the same validated reverse-call plan used by JavaScript.

use std::collections::HashSet;

use crate::codegen::winrt::shared::implementation::{
    ImplementationAbi, ImplementationHandlerKind, ImplementationMethod, ImplementationProjection,
    ImplementationType, WinRtImplementationPlan, project_delegate as delegate_contract,
    project_implementation, project_overridable_interface as shared_overridable_interface,
    validate_type,
};
use crate::codegen::winrt::shared::imports::ireference_inner_type;
use crate::meta::{InterfaceMeta, ParamDirection};
use crate::types::TypeMeta;

use super::naming::{PythonProjectionContext, to_snake_case};
use super::native_types::{FoundationType, foundation_type};
use super::signature::{py_convert_return, py_dynwinrt_type, py_runtime_type_symbol};

pub(super) const HELPERS: &str = r#"
import inspect as _implementation_inspect
from collections.abc import Sequence as _ImplementationSequence
from threading import Lock as _ImplementationLock

_implementation_plan_lock = _ImplementationLock()

_IMPL_INT_BOUNDS = {
    'i8': (-128, 127),
    'u8': (0, 255),
    'i16': (-32768, 32767),
    'u16': (0, 65535),
    'i32': (-2147483648, 2147483647),
    'u32': (0, 4294967295),
    'i64': (-9223372036854775808, 9223372036854775807),
    'u64': (0, 18446744073709551615),
}


def _implementation_check(value, valid, label):
    if not valid:
        raise TypeError(f'{label}: invalid implementation result')
    return value


def _implementation_scalar(value, kind, label):
    bounds = _IMPL_INT_BOUNDS.get(kind)
    if bounds is not None:
        valid = isinstance(value, int) and not isinstance(value, bool) and bounds[0] <= value <= bounds[1]
    elif kind == 'bool':
        valid = isinstance(value, bool)
    elif kind == 'str':
        valid = isinstance(value, str)
    elif kind == 'char16':
        valid = isinstance(value, str) and len(value) == 1 and ord(value) <= 65535
    elif kind == 'guid':
        valid = isinstance(value, UUID)
    elif kind == 'f32':
        valid = (
            isinstance(value, (int, float))
            and not isinstance(value, bool)
            and (not _math_isfinite(value) or abs(value) <= 3.4028234663852886e38)
        )
    elif kind == 'f64':
        valid = isinstance(value, (int, float)) and not isinstance(value, bool)
    else:
        valid = False
    if not valid:
        raise TypeError(f'{label}: invalid implementation result')
    return value


def _implementation_void(result, label):
    if result is not None:
        raise TypeError(f'{label}: void handler must return None')
    return []


def _implementation_field(value, name, label):
    if not isinstance(value, dict) or name not in value:
        raise TypeError(f'{label}: expected a result dict containing {name}')
    return value[name]


def _implementation_array(value, label, bytes_allowed=False, capacity=None):
    if bytes_allowed and isinstance(value, (bytes, bytearray)):
        items = bytes(value)
    elif isinstance(value, _ImplementationSequence) and not isinstance(value, (str, bytes, bytearray, memoryview)):
        items = list(value)
    else:
        raise TypeError(f'{label}: expected a sequence')
    if capacity is not None and len(items) != capacity:
        raise ValueError(f'{label}: FillArray result must match capacity {capacity}')
    return items


def _implementation_reference(value, iid, label):
    if value is None:
        return DynWinRTValue.null_value()
    raw = getattr(value, '_obj', value)
    if not isinstance(raw, DynWinRTValue):
        raise TypeError(f'{label}: expected a managed WinRT value or None')
    # Return a null or released value itself: native marshaling rejects only
    # the released one, which a fresh null_value() would have hidden.
    return raw if raw.is_null() else raw.cast(iid)


def _implementation_sync(value, label):
    if _implementation_inspect.isawaitable(value) or _implementation_inspect.isasyncgen(value):
        if _implementation_inspect.iscoroutine(value):
            value.close()
        raise TypeError(f'{label}: implementation callbacks must return synchronously, not a coroutine or awaitable')
    return value


def _implementation_async_callable(callback):
    return any(_implementation_inspect.iscoroutinefunction(fn) or _implementation_inspect.isasyncgenfunction(fn)
               for fn in (callback, getattr(callback, '__call__', None)))


def _implementation_handler(handlers, name, count, label):
    try:
        member = _implementation_inspect.getattr_static(handlers, name)
    except AttributeError:
        raise TypeError(f'{label}: missing synchronous handler {name}') from None
    if isinstance(member, property):
        raise TypeError(f'{label}: property accessors are not callback handlers: {name}')
    callback = getattr(handlers, name)
    if not callable(callback):
        raise TypeError(f'{label}: missing synchronous handler {name}')
    if _implementation_async_callable(callback):
        raise TypeError(f'{label}.{name}: async handlers are not supported')
    try:
        signature = _implementation_inspect.signature(callback)
    except ValueError:
        pass
    else:
        try:
            signature.bind(*([None] * count))
        except TypeError as error:
            raise TypeError(f'{label}.{name}: invalid handler signature: {error}') from None
    return callback


def _implementation_make_descriptor(spec, plan_box, handlers):
    name, iid_str, method_specs, req_iids, needs_delegate = spec
    bound = {}
    for slot, abi_name, handler_name, arity, _sig_fn, invoke_fn in method_specs:
        bound[slot] = (
            arity,
            _implementation_handler(handlers, handler_name, arity, name),
            invoke_fn,
            f'{name}.{handler_name}',
        )
    if needs_delegate and not callable(getattr(DynWinRTValue, 'invoke_delegate', None)):
        raise TypeError('this interface requires WinRT delegate invocation support in the runtime')
    plan = plan_box[0]
    if plan is None:
        with _implementation_plan_lock:
            plan = plan_box[0]
            if plan is None:
                plan = DynWinRTInterfacePlan.create(
                    name,
                    DynWinRTType.interface(WinGUID.parse(iid_str)),
                    [
                        DynWinRTImplementationMethod(abi_name, slot, sig_fn())
                        for slot, abi_name, _, _, sig_fn, _ in method_specs
                    ],
                    req_iids(),
                )
                plan_box[0] = plan
    def dispatch(vtable_index, args):
        if not isinstance(args, list):
            raise TypeError('implementation arguments must be a list')
        entry = bound.get(vtable_index)
        if entry is None:
            raise ValueError('unknown implementation vtable slot')
        arity, handler, invoke_fn, label = entry
        if len(args) != arity:
            raise TypeError('implementation argument count mismatch')
        return invoke_fn(handler, args, label)
    return DynWinRTImplementationDescriptor(plan, dispatch)


def _override_make_interface(spec, plan_box, target, overridden_names):
    name, iid_str, method_specs, needs_delegate = spec
    bound = {}
    overridden_slots = []
    for slot, abi_name, method_name, arity, _sig_fn, invoke_fn in method_specs:
        if method_name in overridden_names:
            bound[slot] = (
                arity,
                _implementation_handler(target, method_name, arity, name),
                invoke_fn,
                f'{name}.{method_name}',
            )
            overridden_slots.append(slot)
    if not overridden_slots:
        return None
    if needs_delegate and not callable(getattr(DynWinRTValue, 'invoke_delegate', None)):
        raise TypeError('this override interface requires WinRT delegate invocation support in the runtime')
    plan = plan_box[0]
    if plan is None:
        with _implementation_plan_lock:
            plan = plan_box[0]
            if plan is None:
                plan = DynWinRTInterfacePlan.create(
                    name,
                    DynWinRTType.interface(WinGUID.parse(iid_str)),
                    [
                        DynWinRTImplementationMethod(abi_name, slot, sig_fn())
                        for slot, abi_name, _, _, sig_fn, _ in method_specs
                    ],
                    [],
                )
                plan_box[0] = plan
    def dispatch(vtable_index, args):
        if not isinstance(args, list):
            raise TypeError('override arguments must be a list')
        entry = bound.get(vtable_index)
        if entry is None:
            raise ValueError('unknown override vtable slot')
        arity, handler, invoke_fn, label = entry
        if len(args) != arity:
            raise TypeError('override argument count mismatch')
        return invoke_fn(handler, args, label)
    return DynWinRTOverrideInterface.from_plan(plan, overridden_slots, dispatch)

"#;

fn quote(value: &str) -> String {
    serde_json::to_string(value).expect("string serialization")
}

pub(crate) fn overridable_method_name(method: &crate::meta::MethodMeta) -> String {
    if method.is_property_getter {
        format!(
            "get_{}",
            to_snake_case(method.name.strip_prefix("get_").unwrap_or(&method.name))
        )
    } else if method.is_property_setter {
        format!(
            "set_{}",
            to_snake_case(method.name.strip_prefix("put_").unwrap_or(&method.name))
        )
    } else if method.is_event_add {
        format!(
            "add_{}",
            to_snake_case(method.name.strip_prefix("add_").unwrap_or(&method.name))
        )
    } else if method.is_event_remove {
        format!(
            "remove_{}",
            to_snake_case(method.name.strip_prefix("remove_").unwrap_or(&method.name))
        )
    } else {
        to_snake_case(&method.name)
    }
}

fn handler_name(method: &ImplementationMethod) -> String {
    let (prefix, raw) = match method.handler_kind {
        ImplementationHandlerKind::Method => return to_snake_case(&method.name),
        ImplementationHandlerKind::Getter => ("get_", "get_"),
        ImplementationHandlerKind::Setter => ("set_", "put_"),
        ImplementationHandlerKind::Add => ("add_", "add_"),
        ImplementationHandlerKind::Remove => ("remove_", "remove_"),
    };
    format!(
        "{prefix}{}",
        to_snake_case(method.name.strip_prefix(raw).unwrap_or(&method.name))
    )
}

fn input_name(name: &str, index: usize, fill: bool) -> String {
    let mut name = if name.is_empty() {
        format!("arg{index}")
    } else {
        to_snake_case(name)
    };
    if fill {
        name = format!("{name}_capacity");
    }
    if name == "self" || super::naming::is_py_reserved(&name) {
        name.push('_');
    }
    name
}

fn output_names(method: &ImplementationMethod) -> Result<Vec<String>, String> {
    let names = method
        .output_names
        .iter()
        .map(|name| to_snake_case(name))
        .collect::<Vec<_>>();
    if names.iter().collect::<HashSet<_>>().len() != names.len() {
        return Err(format!("{} has colliding output names", method.name));
    }
    Ok(names)
}

fn output_types(method: &ImplementationMethod) -> impl Iterator<Item = &ImplementationType> {
    method
        .parameters
        .iter()
        .filter(|p| p.output_index.is_some())
        .map(|p| &p.typ)
        .chain(method.return_type.iter())
}

fn collect_structs(typ: &ImplementationType, output: &mut Vec<ImplementationType>) {
    match &typ.abi {
        ImplementationAbi::Struct(fields) => {
            if !output
                .iter()
                .any(|candidate| candidate.metadata == typ.metadata)
            {
                output.push(typ.clone());
                for field in fields {
                    collect_structs(field, output);
                }
            }
        }
        ImplementationAbi::Array(element) => collect_structs(element, output),
        ImplementationAbi::Reference => {
            if let Some(inner) = ireference_inner_type(&typ.metadata) {
                collect_structs(
                    &validate_type(inner, false).expect("validated IReference"),
                    output,
                );
            }
        }
        _ => {}
    }
}

struct Projector<'a> {
    context: &'a PythonProjectionContext,
    plan: &'a WinRtImplementationPlan,
    prefix: String,
    structs: Vec<ImplementationType>,
    interface: &'a InterfaceMeta,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnnotationSite {
    Received,
    DelegateWrite,
    // Keep the established interface implementation protocol and its named result types.
    InterfaceHandlerResult,
}
use AnnotationSite::{DelegateWrite, InterfaceHandlerResult, Received};

impl Projector<'_> {
    fn delegate_name(&self, index: usize) -> String {
        self.context.implementation_helper_name(
            self.interface,
            &format!("delegate:{index}"),
            &format!("ImplementationDelegate{index}"),
        )
    }

    fn delegate_result_name(&self, index: usize) -> String {
        self.context.implementation_helper_name(
            self.interface,
            &format!("delegate-result:{index}"),
            &format!("ImplementationDelegate{index}Result"),
        )
    }

    fn delegate_index(&self, typ: &TypeMeta) -> Option<usize> {
        self.plan
            .delegates
            .iter()
            .position(|delegate| delegate.typ.metadata == *typ)
    }

    fn native(&self, typ: &ImplementationType) -> String {
        match &typ.abi {
            ImplementationAbi::Array(element) => {
                format!("DynWinRTType.array_type({})", self.native(element))
            }
            ImplementationAbi::Struct(fields) => {
                let TypeMeta::Struct {
                    namespace, name, ..
                } = &typ.metadata
                else {
                    unreachable!()
                };
                format!(
                    "DynWinRTType.struct_type({}, [{}])",
                    quote(&format!("{namespace}.{name}")),
                    fields
                        .iter()
                        .map(|field| self.native(field))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            ImplementationAbi::Reference => match &typ.metadata {
                TypeMeta::Interface { iid, .. } | TypeMeta::Delegate { iid, .. } => {
                    let kind = if self.delegate_index(&typ.metadata).is_some()
                        || matches!(typ.metadata, TypeMeta::Delegate { .. })
                    {
                        "delegate"
                    } else {
                        "interface"
                    };
                    format!("DynWinRTType.{kind}(WinGUID.parse({}))", quote(iid))
                }
                TypeMeta::RuntimeClass {
                    namespace,
                    name,
                    default_interface,
                } => {
                    let default = validate_type(
                        default_interface
                            .as_deref()
                            .expect("validated default interface"),
                        false,
                    )
                    .expect("validated type");
                    format!(
                        "DynWinRTType.runtime_class({}, {})",
                        quote(&format!("{namespace}.{name}")),
                        self.native(&default)
                    )
                }
                TypeMeta::Parameterized { piid, args, .. } => format!(
                    "DynWinRTType.parameterized(WinGUID.parse({}), [{}])",
                    quote(piid),
                    args.iter()
                        .map(|typ| self
                            .native(&validate_type(typ, false).expect("validated argument")))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                TypeMeta::Object
                | TypeMeta::AsyncAction
                | TypeMeta::AsyncActionWithProgress(_)
                | TypeMeta::AsyncOperation(_)
                | TypeMeta::AsyncOperationWithProgress(_, _) => py_dynwinrt_type(&typ.metadata),
                _ => unreachable!("validated reference"),
            },
            ImplementationAbi::Scalar
            | ImplementationAbi::HResult
            | ImplementationAbi::Enum
            | ImplementationAbi::Guid
            | ImplementationAbi::HString => py_dynwinrt_type(&typ.metadata),
        }
    }

    fn iid(&self, typ: &ImplementationType) -> String {
        if typ.metadata == TypeMeta::Object {
            "WinGUID.parse('af86e2e0-b12d-4c6a-9c5a-d7aa65101e90')".into()
        } else {
            format!("{}.iid()", self.native(typ))
        }
    }

    fn annotation(&self, typ: &ImplementationType, site: AnnotationSite) -> String {
        if let Some(index) = self.delegate_index(&typ.metadata) {
            return format!(
                "{}{} | None",
                self.delegate_name(index),
                if site != Received {
                    " | DynWinRTValue"
                } else {
                    ""
                }
            );
        }
        if let Some(inner) = ireference_inner_type(&typ.metadata) {
            return format!(
                "{}{} | None",
                self.annotation(
                    &validate_type(inner, false).expect("validated IReference"),
                    site
                ),
                if site == DelegateWrite {
                    " | DynWinRTValue"
                } else {
                    ""
                },
            );
        }
        match &typ.abi {
            ImplementationAbi::Array(element) => {
                let container = if site == DelegateWrite {
                    "Sequence"
                } else {
                    "list"
                };
                let array = format!("{container}[{}]", self.annotation(element, site));
                if site == InterfaceHandlerResult && element.metadata == TypeMeta::U8 {
                    format!("{array} | bytes | bytearray")
                } else {
                    array
                }
            }
            ImplementationAbi::Struct(_) => match foundation_type(&typ.metadata) {
                Some(FoundationType::DateTime) => "datetime".into(),
                Some(FoundationType::TimeSpan) => "timedelta".into(),
                None => self.context.reference_name_for_type(&typ.metadata),
            },
            ImplementationAbi::HResult => "int".into(),
            ImplementationAbi::Enum => {
                if self.context.is_known_type(&typ.metadata) {
                    self.context.reference_name_for_type(&typ.metadata)
                } else {
                    "int".into()
                }
            }
            ImplementationAbi::Reference => {
                if typ.metadata == TypeMeta::Object
                    && matches!(site, Received | DelegateWrite)
                    && !self.context.raw_object_returns()
                {
                    return self
                        .context
                        .support_symbol_reference(super::naming::PythonSupportSymbol::ObjectReturn)
                        .to_string();
                }
                let name = match &typ.metadata {
                    TypeMeta::RuntimeClass { .. }
                    | TypeMeta::Interface { .. }
                    | TypeMeta::Parameterized { .. }
                        if self.context.is_known_type(&typ.metadata) =>
                    {
                        self.context.reference_name_for_type(&typ.metadata)
                    }
                    _ => "DynWinRTValue".into(),
                };
                if site == DelegateWrite && name != "DynWinRTValue" {
                    format!("{name} | DynWinRTValue | None")
                } else {
                    format!("{name} | None")
                }
            }
            ImplementationAbi::Scalar | ImplementationAbi::Guid | ImplementationAbi::HString => {
                match typ.metadata {
                    TypeMeta::Bool => "bool",
                    TypeMeta::String | TypeMeta::Char16 => "str",
                    TypeMeta::Guid => "UUID",
                    TypeMeta::F32 | TypeMeta::F64 => "float",
                    _ => "int",
                }
                .into()
            }
        }
    }

    fn struct_symbol(&self, typ: &TypeMeta) -> String {
        let TypeMeta::Struct { name, .. } = typ else {
            unreachable!()
        };
        if self.context.is_packaged() {
            py_runtime_type_symbol(self.context, typ, name)
        } else {
            self.context.reference_name_for_type(typ)
        }
    }

    fn read(&self, typ: &ImplementationType, value: &str) -> String {
        if let Some(index) = self.delegate_index(&typ.metadata) {
            return format!("_{}({value})", self.delegate_name(index));
        }
        if let Some(inner) = ireference_inner_type(&typ.metadata) {
            let inner = validate_type(inner, false).expect("validated IReference value");
            let native = format!(
                "DynWinRTType.register_interface('__dynwinrt_reverse_reference_' + str(iid), iid).add_method('get_Value', DynWinRTMethodSig().add_out({})).method(6).invoke(v.cast(iid), [])",
                self.native(&inner)
            );
            return format!(
                "(lambda v: None if v.is_null() else (lambda iid: {})({}))({value})",
                self.read(&inner, &native),
                self.iid(typ)
            );
        }
        match &typ.abi {
            ImplementationAbi::Array(element) => format!(
                "[{} for v in {value}.as_array().to_values()]",
                self.read(element, "v")
            ),
            ImplementationAbi::Struct(fields) if foundation_type(&typ.metadata).is_none() => {
                let TypeMeta::Struct {
                    fields: metadata, ..
                } = &typ.metadata
                else {
                    unreachable!()
                };
                let fields = metadata
                    .iter()
                    .zip(fields)
                    .enumerate()
                    .map(|(index, (field, typ))| {
                        let expr = match &typ.abi {
                            ImplementationAbi::Reference => {
                                self.read(typ, &format!("s.get_object({index})"))
                            }
                            ImplementationAbi::Struct(_) => {
                                self.read(typ, &format!("s.get_struct({index}).to_value()"))
                            }
                            _ => super::structs::py_struct_field_getter(
                                self.context,
                                &typ.metadata,
                                index,
                            ),
                        };
                        format!("{}={expr}", to_snake_case(&field.name))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "(lambda s: {}({fields}))({value}.as_struct())",
                    self.struct_symbol(&typ.metadata)
                )
            }
            ImplementationAbi::Reference if typ.metadata.is_async() => {
                format!("(lambda v: None if v.is_null() else v)({value})")
            }
            _ => py_convert_return(value, Some(&typ.metadata), false, self.context),
        }
    }

    fn check_scalar(&self, typ: &ImplementationType, value: &str, label: &str) -> String {
        let kind = match typ.metadata.underlying_type() {
            TypeMeta::Bool => "bool",
            TypeMeta::String => "str",
            TypeMeta::Char16 => "char16",
            TypeMeta::Guid => "guid",
            TypeMeta::I8 => "i8",
            TypeMeta::U8 => "u8",
            TypeMeta::I16 => "i16",
            TypeMeta::U16 => "u16",
            TypeMeta::I32 | TypeMeta::Struct { .. } => "i32",
            TypeMeta::U32 => "u32",
            TypeMeta::I64 => "i64",
            TypeMeta::U64 => "u64",
            TypeMeta::F32 => "f32",
            TypeMeta::F64 => "f64",
            _ => unreachable!("validated scalar"),
        };
        format!(
            "_implementation_scalar({value}, '{kind}', {})",
            quote(label)
        )
    }

    fn write(
        &self,
        typ: &ImplementationType,
        value: &str,
        label: &str,
        capacity: Option<&str>,
    ) -> String {
        if let Some(inner) = ireference_inner_type(&typ.metadata) {
            let inner = validate_type(inner, false).expect("validated IReference");
            return format!(
                "(lambda v: DynWinRTValue.null_value() if v is None else _implementation_reference(v, {}, {}) if isinstance(getattr(v, '_obj', v), DynWinRTValue) else DynWinRTValue.box_reference({}, {}))({value})",
                self.iid(typ),
                quote(label),
                self.write(&inner, "v", label, None),
                self.native(&inner)
            );
        }
        match &typ.abi {
            ImplementationAbi::Reference => format!(
                "_implementation_reference({value}, {}, {})",
                self.iid(typ),
                quote(label)
            ),
            ImplementationAbi::Array(element)
                if matches!(element.abi, ImplementationAbi::HResult) =>
            {
                format!(
                    "DynWinRTArray.from_values([{} for v in _implementation_array({value}, {}, False, {})], {}).to_value()",
                    self.write(element, "v", &format!("{label}[]"), None),
                    quote(label),
                    capacity.unwrap_or("None"),
                    self.native(element)
                )
            }
            ImplementationAbi::Array(element) => format!(
                "DynWinRTArray.from_object_values([{} for v in _implementation_array({value}, {}, {}, {})], {}).to_value()",
                self.write(element, "v", &format!("{label}[]"), None),
                quote(label),
                if element.metadata == TypeMeta::U8 {
                    "True"
                } else {
                    "False"
                },
                capacity.unwrap_or("None"),
                self.native(element)
            ),
            ImplementationAbi::Struct(_) => {
                let index = self
                    .structs
                    .iter()
                    .position(|candidate| candidate == typ)
                    .expect("collected struct");
                format!("_{}Struct{index}({value}, {})", self.prefix, quote(label))
            }
            ImplementationAbi::HResult => format!(
                "DynWinRTValue.from_hresult({})",
                self.check_scalar(typ, value, label)
            ),
            ImplementationAbi::Scalar
            | ImplementationAbi::Enum
            | ImplementationAbi::Guid
            | ImplementationAbi::HString => {
                let value = self.check_scalar(typ, value, label);
                let constructor = match typ.metadata {
                    TypeMeta::Bool => "from_bool",
                    TypeMeta::I8 => "from_i8",
                    TypeMeta::U8 => "from_u8",
                    TypeMeta::I16 => "from_i16",
                    TypeMeta::U16 => "from_u16",
                    TypeMeta::Char16 => return format!("DynWinRTValue.from_u16(ord({value}))"),
                    TypeMeta::I32 => "from_i32",
                    TypeMeta::U32 => "from_u32",
                    TypeMeta::I64 => "from_i64",
                    TypeMeta::U64 => "from_u64",
                    TypeMeta::F32 => "from_f32",
                    TypeMeta::F64 => "from_f64",
                    TypeMeta::String => "from_hstring",
                    TypeMeta::Guid => {
                        return format!("DynWinRTValue.from_guid(_dynwinrt_guid({value}))");
                    }
                    TypeMeta::Enum { .. } => {
                        return format!(
                            "DynWinRTValue.enum_value({}, int({value}))",
                            self.native(typ)
                        );
                    }
                    _ => unreachable!("validated scalar"),
                };
                format!("DynWinRTValue.{constructor}({value})")
            }
        }
    }

    fn signature(&self, method: &ImplementationMethod) -> String {
        let mut signature = "DynWinRTMethodSig()".to_string();
        for parameter in &method.parameters {
            let add = match parameter.direction {
                ParamDirection::In => "add_in",
                ParamDirection::Out => "add_out",
                ParamDirection::OutFill => "add_out_fill",
            };
            signature.push_str(&format!(".{add}({})", self.native(&parameter.typ)));
        }
        if let Some(typ) = &method.return_type {
            signature.push_str(&format!(".add_out({})", self.native(typ)));
        }
        signature
    }

    fn default_value(&self, typ: &ImplementationType) -> String {
        match &typ.abi {
            ImplementationAbi::Reference => "DynWinRTValue.null_value()".into(),
            ImplementationAbi::Struct(_) => {
                format!("DynWinRTStruct.create({}).to_value()", self.native(typ))
            }
            ImplementationAbi::Array(_) => unreachable!("nested arrays were rejected"),
            ImplementationAbi::Enum => format!("DynWinRTValue.enum_value({}, 0)", self.native(typ)),
            _ => self.write(
                typ,
                match typ.metadata {
                    TypeMeta::Bool => "False",
                    TypeMeta::String => "''",
                    TypeMeta::Char16 => "'\\0'",
                    TypeMeta::Guid => "UUID(int=0)",
                    _ => "0",
                },
                "delegate fill storage",
                None,
            ),
        }
    }

    fn delegate_fill_input(&self, typ: &ImplementationType, capacity: &str) -> String {
        let ImplementationAbi::Array(element) = &typ.abi else {
            unreachable!("validated FillArray")
        };
        format!(
            "DynWinRTArray.{}([{} for _ in range(_implementation_check({capacity}, isinstance({capacity}, int) and not isinstance({capacity}, bool) and 0 <= {capacity} <= 4294967295, 'delegate capacity'))], {}).to_value()",
            if matches!(element.abi, ImplementationAbi::HResult) {
                "from_values"
            } else {
                "from_object_values"
            },
            self.default_value(element),
            self.native(element)
        )
    }

    fn delegate_call_parts(
        &self,
        method: &ImplementationMethod,
    ) -> Result<(String, String), String> {
        let inputs = method
            .parameters
            .iter()
            .filter_map(|parameter| {
                parameter.input_index.map(|index| {
                    let arg = format!("args[{index}]");
                    if parameter.direction == ParamDirection::OutFill {
                        self.delegate_fill_input(&parameter.typ, &arg)
                    } else {
                        self.write(&parameter.typ, &arg, "delegate argument", None)
                    }
                })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let outputs = output_types(method)
            .enumerate()
            .map(|(index, typ)| self.read(typ, &format!("result[{index}]")))
            .collect::<Vec<_>>();
        let returned = match outputs.as_slice() {
            [] => "None".into(),
            [value] => value.clone(),
            _ => format!(
                "{{ {} }}",
                output_names(method)?
                    .iter()
                    .zip(outputs)
                    .map(|(name, expr)| format!("{}: {expr}", quote(name)))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        };
        Ok((inputs, returned))
    }

    fn delegate_call_body(
        &self,
        method: &ImplementationMethod,
        invoke: impl FnOnce(&str) -> String,
    ) -> Result<String, String> {
        let (inputs, returned) = self.delegate_call_parts(method)?;
        Ok(format!(
            "        if len(args) != {}:\n            raise TypeError('delegate argument count mismatch')\n        result = {}\n        return {returned}\n",
            method.input_count,
            invoke(&inputs),
        ))
    }

    fn parameters(
        &self,
        method: &ImplementationMethod,
        site: AnnotationSite,
    ) -> Result<String, String> {
        let mut names = HashSet::new();
        let mut params = Vec::new();
        for parameter in &method.parameters {
            if let Some(index) = parameter.input_index {
                let fill = parameter.direction == ParamDirection::OutFill;
                let mut name = input_name(&parameter.name, index, fill);
                if name == "self" {
                    name.push('_');
                }
                if !names.insert(name.clone()) {
                    return Err(format!(
                        "{} has colliding handler parameter names",
                        method.name
                    ));
                }
                params.push(format!(
                    "{name}: {}",
                    if fill {
                        "int".into()
                    } else {
                        self.annotation(&parameter.typ, site)
                    }
                ));
            }
        }
        Ok(params.join(", "))
    }

    fn result_name(&self, method: &ImplementationMethod) -> String {
        self.context.implementation_helper_name(
            self.interface,
            &format!("method-result:{}", method.vtable_index),
            &format!("Implementation{}Result", method.name),
        )
    }

    fn result_type(&self, method: &ImplementationMethod, site: AnnotationSite) -> String {
        match method.output_count {
            0 => "None".into(),
            1 => self.annotation(output_types(method).next().expect("single output"), site),
            _ => self.result_name(method),
        }
    }

    fn named_result(
        &self,
        name: &str,
        method: &ImplementationMethod,
        site: AnnotationSite,
    ) -> Result<String, String> {
        let mut declaration = format!("\nclass {name}(TypedDict):\n");
        for (field, typ) in output_names(method)?.iter().zip(output_types(method)) {
            declaration.push_str(&format!("    {field}: {}\n", self.annotation(typ, site)));
        }
        Ok(declaration)
    }
}

pub(super) fn project(
    context: &PythonProjectionContext,
    iface: &InterfaceMeta,
) -> ImplementationProjection {
    project_implementation(iface).and_then(|plan| {
        for method in &iface.methods {
            let name = if method.is_property_getter {
                method.name.strip_prefix("get_").unwrap_or(&method.name)
            } else if method.is_property_setter {
                method.name.strip_prefix("put_").unwrap_or(&method.name)
            } else { &method.name };
            if ["implementation", "implement", "from_implementation"].contains(&to_snake_case(name).as_str()) {
                return Err(format!("{} cannot be implemented: factory name conflicts with outbound member {name}", plan.name));
            }
        }
        project_validated(context, iface, &plan)
    })
        .unwrap_or_else(|reason| ImplementationProjection {
            factory_body: format!("    _dynwinrt_impl_error = {}\n", quote(&reason)),
            factory_declarations: format!("    # {}\n", reason.replace('\n', " ")),
            ..Default::default()
        })
}

pub(super) fn project_delegate(
    context: &PythonProjectionContext,
    iface: &InterfaceMeta,
) -> ImplementationProjection {
    delegate_contract(iface)
        .and_then(|plan| project_validated(context, iface, &plan))
        .unwrap_or_else(|reason| {
            let create = context.implementation_helper_name(iface, "delegate-create", "Create");
            let wrap = context.implementation_helper_name(iface, "delegate-wrap", "FromValue");
            let callable = context.implementation_helper_name(iface, "delegate-callable", "Callable");
            let callback = context.implementation_helper_name(iface, "delegate-callback", "Callback");
            ImplementationProjection {
                factory_body: format!(
                    "\nfrom typing import Never as {callable}\n{callback} = {callable}\n\ndef {create}(callback):\n    raise TypeError({0})\n\ndef {wrap}(value):\n    raise TypeError({0})\n",
                    quote(&reason),
                ),
                factory_declarations: format!(
                    "{callable} = Never\n{callback} = Never\ndef {create}(callback: Never) -> Never: ...\ndef {wrap}(value: Never) -> Never: ...\n"
                ),
                exports: vec![callable, callback, create, wrap],
                ..Default::default()
            }
        })
}

fn project_delegate_root(
    projector: &Projector<'_>,
    mut support: String,
    mut declarations: String,
) -> Result<ImplementationProjection, String> {
    let method = &projector.plan.methods[0];
    let iface = projector.interface;
    let name = &iface.name;
    let create = projector
        .context
        .implementation_helper_name(iface, "delegate-create", "Create");
    let wrap = projector
        .context
        .implementation_helper_name(iface, "delegate-wrap", "FromValue");
    let callable =
        projector
            .context
            .implementation_helper_name(iface, "delegate-callable", "Callable");
    let callback =
        projector
            .context
            .implementation_helper_name(iface, "delegate-callback", "Callback");
    let label = quote(&projector.plan.name);
    let signature = format!("_{name}_signature");
    let method_cache = format!("_{name}_method");
    support.push_str(&format!(
        "\n{signature} = {}\n{method_cache} = [None]\n",
        projector.signature(method),
    ));
    let params = projector.parameters(method, DelegateWrite)?;
    let comma = if params.is_empty() { "" } else { ", " };
    let distinct_read_result = method.output_count > 1
        && output_types(method).any(|typ| {
            projector.annotation(typ, Received) != projector.annotation(typ, DelegateWrite)
        });
    let read_result = if distinct_read_result {
        let name = projector.context.implementation_helper_name(
            iface,
            "delegate-read-result",
            "CallableResult",
        );
        declarations.push_str(&projector.named_result(&name, method, Received)?);
        name
    } else {
        projector.result_type(method, Received)
    };
    declarations.push_str(&format!(
        "\nclass {callable}(Protocol):\n    @property\n    def _obj(self) -> DynWinRTValue: ...\n    def __call__(self{comma}{params}, /) -> {read_result}: ...\n",
    ));
    let callback_inputs = method
        .parameters
        .iter()
        .filter_map(|parameter| {
            parameter.input_index.map(|_| {
                if method.output_count == 0 {
                    let typ = super::delegates::py_delegate_argument_type(
                        &parameter.typ.metadata,
                        projector.context,
                    );
                    return quote(super::type_helpers::unquoted(&typ));
                }
                quote(&if parameter.direction == ParamDirection::OutFill {
                    "int".into()
                } else {
                    projector.annotation(&parameter.typ, Received)
                })
            })
        })
        .collect::<Vec<_>>()
        .join(", ");
    let callback_result = if method.output_count == 0 {
        "object".into()
    } else {
        let writable = projector.result_type(method, DelegateWrite);
        if distinct_read_result {
            format!("{writable} | {read_result}")
        } else {
            writable
        }
    };
    declarations.push_str(&format!(
        "{callback} = Callable[[{callback_inputs}], {}]\n",
        quote(&callback_result),
    ));
    let inputs = method
        .parameters
        .iter()
        .filter_map(|parameter| {
            parameter.input_index.map(|index| {
                let raw = format!("args[{index}]");
                if method.output_count == 0 {
                    super::delegates::py_delegate_argument(
                        &raw,
                        &parameter.typ.metadata,
                        projector.context,
                    )
                } else if parameter.direction == ParamDirection::OutFill {
                    format!("args[{index}].to_u32()")
                } else {
                    projector.read(&parameter.typ, &raw)
                }
            })
        })
        .collect::<Vec<_>>()
        .join(", ");
    let names = output_names(method)?;
    let outputs = method
        .parameters
        .iter()
        .filter(|parameter| parameter.output_index.is_some())
        .map(|parameter| {
            (
                &parameter.typ,
                (parameter.direction == ParamDirection::OutFill)
                    .then_some(parameter.input_index)
                    .flatten(),
            )
        })
        .chain(method.return_type.iter().map(|typ| (typ, None)))
        .enumerate()
        .map(|(index, (typ, fill))| {
            let value = if method.output_count == 1 {
                "result".into()
            } else {
                format!(
                    "_implementation_field(result, {}, {label})",
                    quote(&names[index])
                )
            };
            let capacity = fill.map(|input| format!("args[{input}].to_u32()"));
            projector.write(typ, &value, &projector.plan.name, capacity.as_deref())
        })
        .collect::<Vec<_>>();
    let projected_inputs = if method.input_count == 0 {
        "()".into()
    } else {
        format!("({inputs},)")
    };
    let requirement = super::delegates::runtime_requirement(
        iface
            .methods
            .iter()
            .find(|m| m.name == "Invoke")
            .expect("validated delegate"),
    );
    let create_call = if method.output_count == 0 {
        format!(
            "_dynwinrt_delegate_create(callback, IID_{name}, lambda fn: _dynwinrt_create_delegate(IID_{name}, {name}_PARAM_TYPES, _dynwinrt_project_callback(fn, lambda *args: {projected_inputs})){requirement})"
        )
    } else {
        format!(
            "_dynwinrt_delegate_create_with_signature(callback, IID_{name}, {signature}, lambda *args: {projected_inputs}, lambda args, result: [{}], {label}{requirement})",
            outputs.join(", "),
        )
    };
    let (call_inputs, call_returned) = projector.delegate_call_parts(method)?;
    let factory_body = format!(
        "\ndef {create}(callback):\n    return {create_call}\n\ndef {wrap}(value):\n    return _dynwinrt_delegate_from_value(value, IID_{name}, {signature}, {method_cache}, {}, lambda args: [{call_inputs}], lambda result: {call_returned})\n",
        method.input_count,
    );
    let factory_declarations = format!(
        "def {create}(callback: {callback} | {callable} | DynWinRtDelegate | DynWinRTValue) -> DynWinRTValue: ...\ndef {wrap}(value: DynWinRTValue) -> {callable} | None: ...\n"
    );
    let mut helpers =
        crate::codegen::winrt::shared::implementation_symbols::interface_helpers(iface, true);
    helpers.sort_by(|left, right| left.key.cmp(&right.key));
    let exports = helpers
        .into_iter()
        .filter(|helper| helper.key != "delegate-read-result" || distinct_read_result)
        .map(|helper| {
            projector
                .context
                .implementation_helper_name(iface, &helper.key, &helper.suffix)
        })
        .collect();
    Ok(ImplementationProjection {
        support_code: support,
        declarations,
        factory_body,
        factory_declarations,
        supported: true,
        exports,
    })
}

fn project_validated(
    context: &PythonProjectionContext,
    iface: &InterfaceMeta,
    plan: &WinRtImplementationPlan,
) -> Result<ImplementationProjection, String> {
    let mut structs = Vec::new();
    for method in plan
        .methods
        .iter()
        .chain(plan.delegates.iter().map(|delegate| &delegate.invoke))
    {
        for typ in method
            .parameters
            .iter()
            .map(|parameter| &parameter.typ)
            .chain(method.return_type.iter())
        {
            collect_structs(typ, &mut structs);
        }
    }
    let projector = Projector {
        context,
        plan,
        structs,
        prefix: format!("{}Implementation", iface.name),
        interface: iface,
    };
    let mut support = String::new();
    let mut declarations = String::new();
    let mut result_names = HashSet::new();
    let handler_output = if iface.is_delegate() {
        DelegateWrite
    } else {
        InterfaceHandlerResult
    };
    for (result_name, method, site) in plan
        .methods
        .iter()
        .map(|method| (projector.result_name(method), method, handler_output))
        .chain(plan.delegates.iter().enumerate().map(|(index, delegate)| {
            (
                projector.delegate_result_name(index),
                &delegate.invoke,
                Received,
            )
        }))
    {
        if method.output_count > 1 {
            if !result_names.insert(result_name.clone()) {
                return Err(format!(
                    "{} cannot be implemented: result type name collision {result_name}",
                    plan.name
                ));
            }
            declarations.push_str(&projector.named_result(&result_name, method, site)?);
        }
    }
    for (index, typ) in projector.structs.iter().enumerate() {
        support.push_str(&format!(
            "\ndef _{}Struct{index}(value, label):\n",
            projector.prefix
        ));
        if let Some(kind) = foundation_type(&typ.metadata) {
            let annotation = match kind {
                FoundationType::DateTime => "datetime",
                FoundationType::TimeSpan => "timedelta",
            };
            support.push_str(&format!(
                "    _implementation_check(value, isinstance(value, {annotation}), label)\n    return {}(value).to_value()\n\n",
                context.struct_symbol(&typ.metadata, super::naming::PythonSymbol::PrivatePack)
            ));
            continue;
        }
        support.push_str(&format!(
            "    _implementation_check(value, isinstance(value, {}), label)\n    s = DynWinRTStruct.create({})\n",
            projector.struct_symbol(&typ.metadata), projector.native(typ)
        ));
        let (
            ImplementationAbi::Struct(fields),
            TypeMeta::Struct {
                fields: metadata, ..
            },
        ) = (&typ.abi, &typ.metadata)
        else {
            unreachable!()
        };
        for (index, (field, typ)) in metadata.iter().zip(fields).enumerate() {
            let field_name = to_snake_case(&field.name);
            let value = format!("value.{field_name}");
            let setter = match &typ.abi {
                ImplementationAbi::Reference => format!(
                    "s.set_object({index}, {})",
                    projector.write(typ, &value, &field_name, None)
                ),
                ImplementationAbi::Struct(_) => format!(
                    "s.set_struct({index}, {}.as_struct())",
                    projector.write(typ, &value, &field_name, None)
                ),
                _ => super::structs::py_struct_field_setter(
                    context,
                    &typ.metadata,
                    index,
                    &projector.check_scalar(typ, &value, &field_name),
                ),
            };
            support.push_str(&format!("    {setter}\n"));
        }
        support.push_str("    return s.to_value()\n\n");
    }
    for (index, delegate) in plan.delegates.iter().enumerate() {
        let method = &delegate.invoke;
        let params = projector.parameters(method, DelegateWrite)?;
        let comma = if params.is_empty() { "" } else { ", " };
        declarations.push_str(&format!(
            "\nclass {}(Protocol):\n    @property\n    def _obj(self) -> DynWinRTValue: ...\n    def __call__(self{comma}{params}, /) -> {}: ...\n",
            projector.delegate_name(index), if method.output_count > 1 { projector.delegate_result_name(index) } else { projector.result_type(method, Received) }
        ));
        let body = projector.delegate_call_body(method, |inputs| {
            format!(
                "value.invoke_delegate({}, {}, [{inputs}])",
                projector.iid(&delegate.typ),
                projector.signature(method)
            )
        })?;
        support.push_str(&format!(
            "\ndef _{}(value):\n    if value.is_null():\n        return None\n    def callback(*args):\n{body}    callback._obj = value\n    return callback\n\n",
            projector.delegate_name(index),
        ));
    }
    if iface.is_delegate() {
        return project_delegate_root(&projector, support, declarations);
    }
    let handler_type = context.implementation_helper_name(iface, "handlers", "Handlers");
    declarations.push_str(&format!(
        "\nclass {handler_type}(Protocol):\n    \"\"\"Synchronous handlers; multi-output results are named dicts and FillArray inputs are capacities.\"\"\"\n"
    ));
    let mut handlers = HashSet::new();
    let mut method_specs = Vec::new();
    for method in &plan.methods {
        let handler = handler_name(method);
        if !handlers.insert(handler.clone()) {
            return Err(format!(
                "{} cannot be implemented: handler name collision for {handler}",
                plan.name
            ));
        }
        let params = projector.parameters(method, Received)?;
        declarations.push_str(&format!(
            "    def {handler}(self{}{}) -> {}: ...\n",
            if params.is_empty() { "" } else { ", " },
            params,
            projector.result_type(method, InterfaceHandlerResult)
        ));
        let slot = method.vtable_index;
        let args = method
            .parameters
            .iter()
            .filter_map(|parameter| {
                parameter.input_index.map(|index| {
                    if parameter.direction == ParamDirection::OutFill {
                        format!("args[{index}].to_u32()")
                    } else {
                        projector.read(&parameter.typ, &format!("args[{index}]"))
                    }
                })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let label = format!("{}.{}", plan.name, handler);
        let names = output_names(method)?;
        let mut outputs = Vec::new();
        for (index, (typ, fill)) in method
            .parameters
            .iter()
            .filter(|p| p.output_index.is_some())
            .map(|p| {
                (
                    &p.typ,
                    if p.direction == ParamDirection::OutFill {
                        p.input_index
                    } else {
                        None
                    },
                )
            })
            .chain(method.return_type.iter().map(|typ| (typ, None)))
            .enumerate()
        {
            let value = if method.output_count == 1 {
                "result".into()
            } else {
                format!(
                    "_implementation_field(result, {}, {})",
                    quote(&names[index]),
                    quote(&label)
                )
            };
            let capacity = fill.map(|index| format!("args[{index}].to_u32()"));
            outputs.push(projector.write(
                typ,
                &value,
                &format!("{label}.{}", names[index]),
                capacity.as_deref(),
            ));
        }
        let invoke_expr = if outputs.is_empty() {
            format!(
                "lambda h, args, label: _implementation_void(_implementation_sync(h({args}), label), label)"
            )
        } else {
            format!(
                "lambda h, args, label: (lambda result: [{}])(_implementation_sync(h({args}), label))",
                outputs.join(", ")
            )
        };
        method_specs.push(format!(
            "({slot}, {}, {}, {}, lambda: {}, {invoke_expr})",
            quote(&method.name),
            quote(&handler),
            method.input_count,
            projector.signature(method),
        ));
    }
    let req_iids = plan
        .required_interfaces
        .iter()
        .map(|typ| projector.iid(typ))
        .collect::<Vec<_>>()
        .join(", ");
    let needs_delegate = if plan.delegates.is_empty() {
        "False"
    } else {
        "True"
    };
    let methods_tuple = if method_specs.is_empty() {
        "()".to_string()
    } else {
        format!(
            "(\n            {},\n        )",
            method_specs.join(",\n            ")
        )
    };
    let factory_body = format!(
        "    _dynwinrt_impl_plan = [None]\n\
         \x20   _dynwinrt_impl_spec = (\n\
         \x20       {}, {}, {methods_tuple}, lambda: [{req_iids}], {needs_delegate},\n\
         \x20   )\n",
        quote(&plan.name),
        quote(&plan.iid),
    );
    let requirements = if plan.required_interfaces.is_empty() {
        String::new()
    } else {
        format!(
            "    # Required QI views must be supplied as additional descriptors: {}.\n",
            plan.required_interfaces
                .iter()
                .map(|typ| typ
                    .metadata
                    .type_identity()
                    .definition_name()
                    .unwrap_or("interface")
                    .to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let package_overload = if context.is_packaged() {
        format!(
            "    @overload\n    def implement(cls, handlers: {handler_type}, *additional: DynWinRTImplementationDescriptor, interfaces: Sequence[_PackageImplementationPair]) -> DynWinRTImplementationHandle[{name}]: ...\n    @overload\n",
            name = iface.name
        )
    } else {
        String::new()
    };
    let factory_declarations = format!(
        "{requirements}    def implementation(cls, handlers: {handler_type}) -> DynWinRTImplementationDescriptor: ...\n{package_overload}    def implement(cls, handlers: {handler_type}, *additional: DynWinRTImplementationDescriptor, interfaces: Sequence[tuple[_DynWinRTImplementationFactory[_ImplementationHandlers], _ImplementationHandlers]] = ...) -> DynWinRTImplementationHandle[{name}]: ...\n    def from_implementation(cls, owner: DynWinRTImplementation | DynWinRTImplementationHandle[object]) -> {name}: ...\n\n",
        name = iface.name
    );
    let mut exports = vec![handler_type];
    exports.extend((0..plan.delegates.len()).map(|index| projector.delegate_name(index)));
    exports.extend(result_names);
    exports.sort();
    Ok(ImplementationProjection {
        support_code: support,
        declarations,
        factory_body,
        factory_declarations,
        supported: true,
        exports,
    })
}

pub(crate) struct ComposableOverrideMethod {
    pub(crate) method_name: String,
    pub(crate) base_method_body: String,
    pub(crate) base_method_stub: String,
}

pub(crate) struct ComposableOverrideProjection {
    pub(crate) registration_code: String,
    pub(crate) support_code: String,
    pub(crate) declarations: String,
    pub(crate) spec_expr: String,
    pub(crate) methods: Vec<ComposableOverrideMethod>,
}

/// Project one `[Overridable]` interface of a composable runtime class into:
/// - runtime support helpers (struct packers & embedded delegate adapters),
/// - a lazy override spec tuple consumed by `_override_make_interface`,
/// - Python base methods (invoking `self._obj.cast_base(IID_...)`) for `super()`,
/// - matching `.pyi` stub declarations (plus multi-out `TypedDict`s when needed).
pub(crate) fn project_overridable_interface(
    context: &PythonProjectionContext,
    iface: &InterfaceMeta,
    iface_index: usize,
    reg_var: &str,
    iid_var: &str,
    class_name: &str,
) -> Result<ComposableOverrideProjection, String> {
    let plan = shared_overridable_interface(iface)?;
    let mut structs = Vec::new();
    for method in plan
        .methods
        .iter()
        .chain(plan.delegates.iter().map(|delegate| &delegate.invoke))
    {
        for typ in method
            .parameters
            .iter()
            .map(|parameter| &parameter.typ)
            .chain(method.return_type.iter())
        {
            collect_structs(typ, &mut structs);
        }
    }
    let prefix = format!("dynwinrt_ovr{iface_index}_{}", iface.name);
    let projector = Projector {
        context,
        plan: &plan,
        structs,
        prefix: prefix.clone(),
        interface: iface,
    };

    let mut support = String::new();
    let mut declarations = String::new();
    for (index, typ) in projector.structs.iter().enumerate() {
        support.push_str(&format!("\ndef _{prefix}Struct{index}(value, label):\n"));
        if let Some(kind) = foundation_type(&typ.metadata) {
            let annotation = match kind {
                FoundationType::DateTime => "datetime",
                FoundationType::TimeSpan => "timedelta",
            };
            support.push_str(&format!(
                "    _implementation_check(value, isinstance(value, {annotation}), label)\n    return {}(value).to_value()\n\n",
                context.struct_symbol(&typ.metadata, super::naming::PythonSymbol::PrivatePack)
            ));
            continue;
        }
        support.push_str(&format!(
            "    _implementation_check(value, isinstance(value, {}), label)\n    s = DynWinRTStruct.create({})\n",
            projector.struct_symbol(&typ.metadata),
            projector.native(typ)
        ));
        let (
            ImplementationAbi::Struct(fields),
            TypeMeta::Struct {
                fields: metadata, ..
            },
        ) = (&typ.abi, &typ.metadata)
        else {
            unreachable!()
        };
        for (field_index, (field, typ)) in metadata.iter().zip(fields).enumerate() {
            let field_name = to_snake_case(&field.name);
            let value = format!("value.{field_name}");
            let setter = match &typ.abi {
                ImplementationAbi::Reference => format!(
                    "s.set_object({field_index}, {})",
                    projector.write(typ, &value, &field_name, None)
                ),
                ImplementationAbi::Struct(_) => format!(
                    "s.set_struct({field_index}, {}.as_struct())",
                    projector.write(typ, &value, &field_name, None)
                ),
                _ => super::structs::py_struct_field_setter(
                    context,
                    &typ.metadata,
                    field_index,
                    &projector.check_scalar(typ, &value, &field_name),
                ),
            };
            support.push_str(&format!("    {setter}\n"));
        }
        support.push_str("    return s.to_value()\n\n");
    }

    for (index, delegate) in plan.delegates.iter().enumerate() {
        let method = &delegate.invoke;
        let delegate_type_name = projector.delegate_name(index);
        let result_type_name = if method.output_count > 1 {
            let name = format!("_{class_name}Ovr{iface_index}Delegate{index}Result");
            declarations.push_str(&projector.named_result(&name, method, Received)?);
            name
        } else {
            projector.result_type(method, Received)
        };
        let params = projector.parameters(method, DelegateWrite)?;
        let comma = if params.is_empty() { "" } else { ", " };
        declarations.push_str(&format!(
            "\nclass {delegate_type_name}(Protocol):\n    @property\n    def _obj(self) -> DynWinRTValue: ...\n    def __call__(self{comma}{params}, /) -> {result_type_name}: ...\n",
        ));
        let body = projector.delegate_call_body(method, |inputs| {
            format!(
                "value.invoke_delegate({}, {}, [{inputs}])",
                projector.iid(&delegate.typ),
                projector.signature(method)
            )
        })?;
        support.push_str(&format!(
            "\ndef _{delegate_type_name}(value):\n    if value.is_null():\n        return None\n    def callback(*args):\n{body}    callback._obj = value\n    return callback\n\n",
        ));
    }

    let mut seen_names = HashSet::new();
    let mut method_specs = Vec::with_capacity(plan.methods.len());
    let mut methods = Vec::with_capacity(plan.methods.len());

    for method in &plan.methods {
        let method_name = handler_name(method);
        if !seen_names.insert(method_name.clone()) {
            return Err(format!(
                "{} cannot be overridden: colliding method name {method_name}",
                plan.name
            ));
        }

        let slot = method.vtable_index;
        let label = format!("{}.{}", plan.name, method_name);
        let names = output_names(method)?;

        // Multi-output result TypedDict declaration (stub-only)
        let stub_return_type = if method.output_count > 1 {
            let dict_name = format!("_{class_name}Ovr{iface_index}Slot{slot}Result");
            declarations.push_str(&projector.named_result(
                &dict_name,
                method,
                InterfaceHandlerResult,
            )?);
            dict_name
        } else {
            projector.result_type(method, InterfaceHandlerResult)
        };

        // Reverse-dispatch invocation spec (native -> Python override)
        let reverse_args = method
            .parameters
            .iter()
            .filter_map(|parameter| {
                parameter.input_index.map(|index| {
                    if parameter.direction == ParamDirection::OutFill {
                        format!("args[{index}].to_u32()")
                    } else {
                        projector.read(&parameter.typ, &format!("args[{index}]"))
                    }
                })
            })
            .collect::<Vec<_>>()
            .join(", ");
        let mut reverse_outputs = Vec::new();
        for (index, (typ, fill)) in method
            .parameters
            .iter()
            .filter(|p| p.output_index.is_some())
            .map(|p| {
                (
                    &p.typ,
                    if p.direction == ParamDirection::OutFill {
                        p.input_index
                    } else {
                        None
                    },
                )
            })
            .chain(method.return_type.iter().map(|typ| (typ, None)))
            .enumerate()
        {
            let value = if method.output_count == 1 {
                "result".into()
            } else {
                format!(
                    "_implementation_field(result, {}, {})",
                    quote(&names[index]),
                    quote(&label)
                )
            };
            let capacity = fill.map(|index| format!("args[{index}].to_u32()"));
            reverse_outputs.push(projector.write(
                typ,
                &value,
                &format!("{label}.{}", names[index]),
                capacity.as_deref(),
            ));
        }
        let invoke_expr = if reverse_outputs.is_empty() {
            "lambda h, args, label: _implementation_void(_implementation_sync(h(), label), label)"
                .replace("h()", &format!("h({reverse_args})"))
        } else {
            format!(
                "lambda h, args, label: (lambda result: [{}])(_implementation_sync(h({reverse_args}), label))",
                reverse_outputs.join(", ")
            )
        };
        method_specs.push(format!(
            "({slot}, {}, {}, {}, lambda: {}, {invoke_expr})",
            quote(&method.name),
            quote(&method_name),
            method.input_count,
            projector.signature(method),
        ));

        // Base method parameters (Python -> native inner via cast_base)
        let mut param_names_set = HashSet::new();
        let mut py_param_names = Vec::new();
        let mut py_stub_params = Vec::new();
        let mut outbound_args = Vec::new();
        for parameter in &method.parameters {
            if let Some(index) = parameter.input_index {
                let fill = parameter.direction == ParamDirection::OutFill;
                let pname = input_name(&parameter.name, index, fill);
                if !param_names_set.insert(pname.clone()) {
                    return Err(format!(
                        "{} has colliding parameter names in {}",
                        plan.name, method.name
                    ));
                }
                let annotation = if fill {
                    "int".to_string()
                } else {
                    projector.annotation(&parameter.typ, Received)
                };
                py_param_names.push(pname.clone());
                py_stub_params.push(format!("{pname}: {annotation}"));
                let arg_expr = if fill {
                    projector.delegate_fill_input(&parameter.typ, &pname)
                } else {
                    projector.write(&parameter.typ, &pname, &format!("{label}.{pname}"), None)
                };
                outbound_args.push(arg_expr);
            }
        }
        let runtime_sig = if py_param_names.is_empty() {
            "self".to_string()
        } else {
            format!("self, {}", py_param_names.join(", "))
        };
        let stub_sig = if py_stub_params.is_empty() {
            "self".to_string()
        } else {
            format!("self, {}", py_stub_params.join(", "))
        };
        let call_expr = format!(
            "{reg_var}[{slot}].invoke_all(_base, [{}])",
            outbound_args.join(", ")
        );
        let base_method_body = match method.output_count {
            0 => format!(
                "    def {method_name}({runtime_sig}):\n\
                 \x20       _base = self._obj.cast_base({iid_var})\n\
                 \x20       try:\n\
                 \x20           {call_expr}\n\
                 \x20       finally:\n\
                 \x20           _base.release()\n\
                 \x20       return None\n"
            ),
            1 => {
                let out_typ = output_types(method).next().expect("single output");
                let read_expr = projector.read(out_typ, "_res[0]");
                format!(
                    "    def {method_name}({runtime_sig}):\n\
                     \x20       _base = self._obj.cast_base({iid_var})\n\
                     \x20       try:\n\
                     \x20           _res = {call_expr}\n\
                     \x20       finally:\n\
                     \x20           _base.release()\n\
                     \x20       return {read_expr}\n"
                )
            }
            _ => {
                let entries = names
                    .iter()
                    .zip(output_types(method))
                    .enumerate()
                    .map(|(index, (field_name, typ))| {
                        format!(
                            "{}: {}",
                            quote(field_name),
                            projector.read(typ, &format!("_res[{index}]"))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "    def {method_name}({runtime_sig}):\n\
                     \x20       _base = self._obj.cast_base({iid_var})\n\
                     \x20       try:\n\
                     \x20           _res = {call_expr}\n\
                     \x20       finally:\n\
                     \x20           _base.release()\n\
                     \x20       return {{ {entries} }}\n"
                )
            }
        };
        let base_method_stub =
            format!("    def {method_name}({stub_sig}) -> {stub_return_type}: ...\n");

        methods.push(ComposableOverrideMethod {
            method_name,
            base_method_body,
            base_method_stub,
        });
    }

    let mut registration_code = format!("{reg_var} = {{\n");
    for method in &plan.methods {
        let slot = method.vtable_index;
        registration_code.push_str(&format!(
            "    {slot}: {}._bind_slot({slot}),\n",
            projector.signature(method),
        ));
    }
    registration_code.push_str("}\n");

    let needs_delegate = if plan.delegates.is_empty() {
        "False"
    } else {
        "True"
    };
    let methods_tuple = format!("(\n        {},\n    )", method_specs.join(",\n        "));
    let spec_expr = format!(
        "({}, {}, {methods_tuple}, {needs_delegate})",
        quote(&plan.name),
        quote(&plan.iid),
    );
    Ok(ComposableOverrideProjection {
        registration_code,
        support_code: support,
        declarations,
        spec_expr,
        methods,
    })
}

pub(super) fn exports(context: &PythonProjectionContext, iface: &InterfaceMeta) -> Vec<String> {
    let mut projected = iface.clone();
    projected.name = context.projected_name_for_interface(iface);
    if iface.is_delegate() {
        project_delegate(context, &projected).exports
    } else {
        project(context, &projected).exports
    }
}
