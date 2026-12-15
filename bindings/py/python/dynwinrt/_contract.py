# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Runtime ABI version and capability contract for generated Python packages."""

from __future__ import annotations

from collections.abc import Collection
from typing import Final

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
