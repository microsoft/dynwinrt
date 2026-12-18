# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import pytest

import dynwinrt


def test_runtime_contract_exports_and_default_compatibility():
    assert isinstance(dynwinrt.RUNTIME_ABI_VERSION, int)
    assert dynwinrt.RUNTIME_ABI_VERSION == 1
    assert "RUNTIME_ABI_VERSION" in dynwinrt.__all__
    assert isinstance(dynwinrt.RUNTIME_CAPABILITIES, frozenset)
    assert "RUNTIME_CAPABILITIES" in dynwinrt.__all__
    for capability in (
        "winrt-core",
        "projected-lifetime-scope",
        "interface-implementations",
        "delegate-signatures",
        "implicit-mta",
        "buffer-protocol",
        "try-query-interface",
        "async-coroutine",
        "async-info",
        "collection-views",
        "com-projection-support-v1",
    ):
        assert capability in dynwinrt.RUNTIME_CAPABILITIES

    dynwinrt._require_runtime_contract(
        dynwinrt.RUNTIME_ABI_VERSION,
        dynwinrt.RUNTIME_ABI_VERSION + 1,
        ("winrt-core", "projected-lifetime-scope", "try-query-interface"),
    )
    dynwinrt._require_runtime_contract(
        dynwinrt.RUNTIME_ABI_VERSION,
        dynwinrt.RUNTIME_ABI_VERSION + 1,
    )


def test_runtime_contract_rejects_incompatible_abi_versions():
    with pytest.raises(RuntimeError, match="Incompatible dynwinrt runtime ABI version"):
        dynwinrt._require_runtime_contract(
            dynwinrt.RUNTIME_ABI_VERSION + 1,
            dynwinrt.RUNTIME_ABI_VERSION + 2,
        )
    with pytest.raises(RuntimeError, match="Incompatible dynwinrt runtime ABI version"):
        dynwinrt._require_runtime_contract(0, dynwinrt.RUNTIME_ABI_VERSION)


def test_runtime_contract_rejects_missing_capabilities():
    with pytest.raises(
        RuntimeError,
        match="missing required capabilities future-cap-a, future-cap-b",
    ):
        dynwinrt._require_runtime_contract(
            dynwinrt.RUNTIME_ABI_VERSION,
            dynwinrt.RUNTIME_ABI_VERSION + 1,
            ("future-cap-b", "winrt-core", "future-cap-a"),
        )


@pytest.mark.parametrize(
    ("min_abi", "max_abi"),
    [
        (True, 2),
        (1, False),
        (-1, 2),
        (2, 2),
        (3, 2),
        ("1", 2),  # type: ignore[arg-type]
    ],
)
def test_runtime_contract_rejects_invalid_abi_bounds(min_abi, max_abi):
    with pytest.raises(ValueError, match="Invalid runtime ABI range"):
        dynwinrt._require_runtime_contract(min_abi, max_abi)
