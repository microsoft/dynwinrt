# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Run recursive stubtest with the opt-in module's import precondition prepared.

Only its initial import uses a simulated packaged process. The real public
identity probe is restored before stubtest inspects every module and signature.
Actual startup behavior is covered separately by test_winappsdk.py.
"""

from importlib import import_module
import sys
import typing
from unittest.mock import patch

import mypy.nodes
import mypy.stubtest

import dynwinrt


def _verify_newtype_or_delegate(
    original_verify,
    stub: mypy.nodes.TypeInfo,
    runtime: typing.Any,
    object_path: list[str],
    *,
    is_alias_target: bool = False,
):
    if stub.is_newtype and isinstance(runtime, typing.NewType):
        if runtime.__name__ != stub.name:
            yield mypy.stubtest.Error(
                object_path,
                f"NewType name mismatch: stub has {stub.name!r}, runtime has {runtime.__name__!r}",
                stub,
                runtime,
            )
            return
        expected_base = stub.bases[0].type.fullname if stub.bases else None
        actual_base = f"{runtime.__supertype__.__module__}.{runtime.__supertype__.__qualname__}"
        if expected_base is not None and actual_base != expected_base:
            yield mypy.stubtest.Error(
                object_path,
                f"NewType supertype mismatch: stub has {expected_base!r}, runtime has {actual_base!r}",
                stub,
                runtime,
            )
            return
        return
    yield from original_verify(
        stub, runtime, object_path, is_alias_target=is_alias_target
    )


if __name__ == "__main__":
    _orig_verify_typeinfo = mypy.stubtest.verify.registry[mypy.nodes.TypeInfo]

    @mypy.stubtest.verify.register(mypy.nodes.TypeInfo)
    def _verify_typeinfo_with_newtype(
        stub: mypy.nodes.TypeInfo,
        runtime: typing.Any,
        object_path: list[str],
        *,
        is_alias_target: bool = False,
    ):
        yield from _verify_newtype_or_delegate(
            _orig_verify_typeinfo,
            stub,
            runtime,
            object_path,
            is_alias_target=is_alias_target,
        )

    with patch.object(dynwinrt, "has_package_identity", return_value=True):
        import_module("dynwinrt.auto_init")
    sys.exit(mypy.stubtest.main())
