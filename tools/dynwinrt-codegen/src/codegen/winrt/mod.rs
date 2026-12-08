// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Windows Runtime code generation.

pub mod extensions;
pub mod javascript;
pub mod python;
pub(crate) mod shared;

pub(crate) const IBUFFER_IID: &str = "905a0fe0-bc53-11df-8c49-001e4fc686da";
pub(crate) const IMEMORY_BUFFER_IID: &str = "fbc4dd2a-245b-11e4-af98-689423260cf8";
pub(crate) const IMEMORY_BUFFER_REFERENCE_IID: &str = "fbc4dd29-245b-11e4-af98-689423260cf8";

pub(crate) fn is_ibuffer_interface(namespace: &str, name: &str, iid: &str) -> bool {
    namespace == "Windows.Storage.Streams"
        && name == "IBuffer"
        && iid.eq_ignore_ascii_case(IBUFFER_IID)
}

pub(crate) fn is_ibuffer_type(typ: &crate::types::TypeMeta) -> bool {
    matches!(
        typ,
        crate::types::TypeMeta::Interface {
            namespace,
            name,
            iid,
        } if is_ibuffer_interface(namespace, name, iid)
    )
}

pub(crate) fn is_buffer_class(namespace: &str, name: &str) -> bool {
    namespace == "Windows.Storage.Streams" && name == "Buffer"
}

pub(crate) fn is_imemory_buffer_interface(namespace: &str, name: &str, iid: &str) -> bool {
    namespace == "Windows.Foundation"
        && name == "IMemoryBuffer"
        && iid.eq_ignore_ascii_case(IMEMORY_BUFFER_IID)
}

pub(crate) fn is_imemory_buffer_reference_interface(
    namespace: &str,
    name: &str,
    iid: &str,
) -> bool {
    namespace == "Windows.Foundation"
        && name == "IMemoryBufferReference"
        && iid.eq_ignore_ascii_case(IMEMORY_BUFFER_REFERENCE_IID)
}

pub(crate) fn is_memory_buffer_interface(namespace: &str, name: &str, iid: &str) -> bool {
    is_imemory_buffer_interface(namespace, name, iid)
        || is_imemory_buffer_reference_interface(namespace, name, iid)
}

pub(crate) fn class_implements_memory_buffer(class: &crate::meta::ClassMeta) -> bool {
    class
        .default_interface
        .iter()
        .chain(class.required_interfaces.iter())
        .any(|iface| is_memory_buffer_interface(&iface.namespace, &iface.name, &iface.iid))
}
