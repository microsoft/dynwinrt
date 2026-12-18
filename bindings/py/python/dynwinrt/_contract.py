# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Runtime ABI version and capability contract for generated Python packages."""

from __future__ import annotations

from collections.abc import Collection
from importlib import import_module
from typing import Final

__all__ = ["RUNTIME_ABI_VERSION", "RUNTIME_CAPABILITIES", "_require_runtime_contract"]


def _supports_com_projection_v1(native: object) -> bool:
    com = getattr(native, "_com", None)
    required = (
        "DynComValue",
        "DynComInterface",
        "DynComMethodHandle",
        "DynComBorrowedCopyPlan",
        "DynComAsync",
        "create_object_handle",
        "create_sink_handle",
    )
    return all(callable(getattr(com, name, None)) for name in required)


def _supports_projection_v1(native: object) -> bool:
    # Check the extension itself, without importing the projection or probing
    # package metadata. Optional fast paths have fallbacks in the support module.
    required = (
        "DynWinRTType",
        "DynWinRTMethodSig",
        "DynWinRTMethodHandle",
        "DynWinRTValue",
        "DynWinRTArray",
        "DynWinRTStruct",
        "DynWinRtDelegate",
        "DynWinRTDelegateMethod",
        "DynWinRTOverrideInterface",
        "WinGUID",
        "DynWinRTInterfacePlan",
        "DynWinRTImplementationMethod",
        "DynWinRTImplementation",
        "DynWinRTImplementationDescriptor",
        "DynWinRTImplementationHandle",
        "to_winrt_object",
        "unbox_object",
        "_dynwinrt_array",
        "_dynwinrt_bind_overload",
        "_dynwinrt_datetime_to_ticks",
        "_dynwinrt_guid",
        "_dynwinrt_map",
        "_dynwinrt_map_view",
        "_dynwinrt_new_map",
        "_dynwinrt_new_vector",
        "_dynwinrt_ticks_to_datetime",
        "_dynwinrt_ticks_to_timedelta",
        "_dynwinrt_timedelta_to_ticks",
        "_dynwinrt_cache_projected",
        "_dynwinrt_projected_from_native",
        "_dynwinrt_track_projected",
        "_dynwinrt_uuid",
        "_dynwinrt_vector",
        "_dynwinrt_vector_view",
        "_dynwinrt_wrap_delegate_callback",
    )
    if not all(callable(getattr(native, name, None)) for name in required):
        return False
    members = {
        "_active_projected_lifetime_scope": ("set", "reset"),
        "WinGUID": ("parse",),
        "DynWinRTType": ("register_interface", "add_method", "method", "object", "interface"),
        "DynWinRTMethodSig": ("add_out",),
        "DynWinRTMethodHandle": ("invoke", "invoke_all"),
        "DynWinRTValue": (
            "_try_query_interface", "_to_string_exact", "invoke_delegate",
            "is_released", "is_null", "cast", "release", "null_value", "box_reference",
            # The method-handle fallback uses these conversions instead of fast accessors.
            "from_hstring", "from_bool", "from_i32", "from_u32", "from_i64",
            "from_u64", "from_f32", "from_f64", "to_string", "to_number",
            "to_u32", "to_i64", "to_u64", "to_f64", "to_bool",
        ),
        "DynWinRtDelegate": ("create", "create_with_signature", "to_value", "release"),
        "DynWinRTDelegateMethod": ("create", "invoke"),
        "DynWinRTInterfacePlan": ("create",),
        "DynWinRTImplementation": ("create", "to_value"),
        "DynWinRTImplementationHandle": ("_create", "to_value"),
        "DynWinRTOverrideInterface": ("from_plan",),
    }
    for owner, names in members.items():
        target = getattr(native, owner, None)
        if not all(callable(getattr(target, name, None)) for name in names):
            return False
    value = getattr(native, "DynWinRTValue")
    factory = getattr(value, "_cached_activation_factory", None)
    if factory is None:
        factory = getattr(value, "activation_factory", None)
    exact = getattr(native, "_dynwinrt_projected_from_native_exact", None)
    return callable(factory) and (exact is None or callable(exact))


_native = import_module(".dynwinrt", __package__)
RUNTIME_ABI_VERSION: Final[int] = 1
RUNTIME_CAPABILITIES: Final[frozenset[str]] = frozenset(
    {
        "winrt-core",
        "projected-lifetime-scope",
        "interface-implementations",
        "delegate-signatures",
        "implicit-mta",
        "buffer-protocol",
        "try-query-interface",
        "async-coroutine",
        "async-info",
        "composable-overrides",
        "runtime-class-name",
        "value-unbox",
        "collection-views",
    }
    | (
        {"com-projection-support-v1"}
        if _supports_com_projection_v1(_native)
        else set[str]()
    )
    | (
        {"uncounted-fill"}
        if callable(getattr(getattr(_native, "DynWinRTMethodSig", None), "without_fill_count", None))
        else set[str]()
    )
    | (
        {"projection-support-v1"}
        if _supports_projection_v1(_native)
        else set[str]()
    )
)


def _is_abi_bound(value: object) -> bool:
    return not isinstance(value, bool) and isinstance(value, int)


def _require_runtime_contract(
    min_abi: int,
    max_abi_exclusive: int,
    required_capabilities: Collection[str] = (),
) -> None:
    """Validate that this dynwinrt runtime satisfies a generated package's ABI contract."""
    if (
        not _is_abi_bound(min_abi)
        or not _is_abi_bound(max_abi_exclusive)
        or min_abi < 0
        or min_abi >= max_abi_exclusive
    ):
        raise ValueError(
            f"Invalid runtime ABI range: min_abi={min_abi!r}, "
            f"max_abi_exclusive={max_abi_exclusive!r}"
        )
    if not (min_abi <= RUNTIME_ABI_VERSION < max_abi_exclusive):
        raise RuntimeError(
            f"Incompatible dynwinrt runtime ABI version {RUNTIME_ABI_VERSION}: "
            f"generated bindings require ABI >={min_abi},<{max_abi_exclusive}. "
            "Install a compatible 'dynwinrt' runtime or regenerate bindings with a "
            "matching 'dynwinrt-codegen'."
        )
    missing = sorted(set(required_capabilities) - RUNTIME_CAPABILITIES)
    if missing:
        raise RuntimeError(
            "Incompatible dynwinrt runtime: missing required capabilities "
            f"{', '.join(missing)}. Upgrade 'dynwinrt' or regenerate bindings "
            "with a matching 'dynwinrt-codegen'."
        )
