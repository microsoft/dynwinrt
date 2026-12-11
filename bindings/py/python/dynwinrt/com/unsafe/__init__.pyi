# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

from typing import SupportsIndex

from dynwinrt.com import DynComOwnedHandle

__all__ = [
    "adopt_owned_handle",
]


def adopt_owned_handle(
    handle: SupportsIndex,
    cleanup: str,
    *,
    thread_affine: bool | None = ...,
) -> DynComOwnedHandle: ...
