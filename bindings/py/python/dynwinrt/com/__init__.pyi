# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import sys
from types import TracebackType
from typing import Any, Final, Literal, SupportsIndex, TypeAlias, TypeVar, final
from uuid import UUID

from dynwinrt import DynWinRTValue, WinGUID
from dynwinrt.com.unsafe import DynComValue

if sys.version_info >= (3, 13):
    from types import CapsuleType as _CapsuleType
else:
    _CapsuleType: TypeAlias = Any

_T = TypeVar("_T")
_GuidLike: TypeAlias = WinGUID | UUID | str

__all__ = [
    "COINIT_MULTITHREADED",
    "COINIT_APARTMENTTHREADED",
    "CLSCTX_INPROC_SERVER",
    "CLSCTX_INPROC_HANDLER",
    "CLSCTX_LOCAL_SERVER",
    "CLSCTX_REMOTE_SERVER",
    "CLSCTX_ALL",
    "ComApartment",
    "initialize_com",
    "uninitialize_com",
    "project_as",
    "to_capsule",
    "from_capsule",
    "from_winrt",
    "to_winrt",
]

COINIT_MULTITHREADED: Final[int]
COINIT_APARTMENTTHREADED: Final[int]
CLSCTX_INPROC_SERVER: Final[int]
CLSCTX_INPROC_HANDLER: Final[int]
CLSCTX_LOCAL_SERVER: Final[int]
CLSCTX_REMOTE_SERVER: Final[int]
CLSCTX_ALL: Final[int]


@final
class ComApartment:
    def __new__(cls, apartment_type: SupportsIndex = ...) -> ComApartment: ...
    @property
    def apartment_type(self) -> int: ...
    @property
    def is_active(self) -> bool: ...
    def __enter__(self) -> ComApartment: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        traceback: TracebackType | None,
    ) -> Literal[False]: ...
    def close(self) -> None: ...


def initialize_com(apartment_type: SupportsIndex = ...) -> None: ...
def uninitialize_com() -> None: ...
def project_as(value: object, interface_cls: type[_T]) -> _T: ...
def to_capsule(value: object, name: str = ...) -> _CapsuleType: ...
def from_capsule(
    capsule: _CapsuleType,
    iid: _GuidLike | None = ...,
    name: str = ...,
    *,
    adopt: bool = ...,
) -> DynComValue: ...
def from_winrt(value: object) -> DynComValue: ...
def to_winrt(value: object) -> DynWinRTValue: ...
