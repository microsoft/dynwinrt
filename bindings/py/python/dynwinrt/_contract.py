# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Runtime ABI version and capability contract for generated Python packages."""

from __future__ import annotations

from collections.abc import Collection
from importlib import import_module
from typing import Final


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
    return all(
        callable(getattr(getattr(native, owner, None), name, None))
        for owner, name in (
            ("_active_projected_lifetime_scope", "set"),
            ("_active_projected_lifetime_scope", "reset"),
            ("DynWinRTValue", "_try_query_interface"),
            ("DynWinRTValue", "_to_string_exact"),
            ("DynWinRTValue", "invoke_delegate"),
            ("DynWinRtDelegate", "create_with_signature"),
            ("DynWinRTDelegateMethod", "create"),
            ("DynWinRTInterfacePlan", "create"),
            ("DynWinRTImplementationHandle", "_create"),
            ("DynWinRTOverrideInterface", "from_plan"),
        )
    )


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
        {"projection-support-v1"}
        if _supports_projection_v1(import_module(".dynwinrt", __package__))
        else set()
    )
)


def _require_runtime_contract(
    min_abi: int,
    max_abi_exclusive: int,
    required_capabilities: Collection[str] = (),
) -> None:
    """Validate that this dynwinrt runtime satisfies a generated package's ABI contract."""
    if (
        isinstance(min_abi, bool)
        or isinstance(max_abi_exclusive, bool)
        or not isinstance(min_abi, int)
        or not isinstance(max_abi_exclusive, int)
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
