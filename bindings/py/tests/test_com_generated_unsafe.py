# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""End-to-end live runtime tests for Wave 8 PR W8-7 generated Python `*Unsafe`
companions, PEP 562 lazy `com/unsafe` index, `support.json`, and PEP 517 wheels.

Exercises generated `*Unsafe` classes against ABI-accurate full-vtable COM
fixtures and real Windows COM/Win32 resources (`CoTaskMemAlloc`, GDI `HBITMAP`,
`CoGetMalloc` `IMalloc`, `IShellLinkW`):
- Single output (`ownership=...`, `cleanup=...`, `nullable=...`, `slot=...`)
- Multi-output `NamedTuple` (`PointerOutput`, attribute + unpacking access)
- `ownership="com"` with `iid=` and `as_type=` projection + refcount conservation
- `DirectReturn` pointer and handle (`ID3DBlobUnsafe`, `ID2D1HwndRenderTargetUnsafe`)
- `InterfaceReplacement` (`consumes_old` pre-dispatch in-place rollback via
  `DynComRaw._rollback_transfer`, post-entry replacement, `preserves_old`,
  `unchanged` violation cleanup, owner non-aliasing)
- `CountedBuffer` fixed-length (`CountConst = 128`) & bounded memory enforcement
- Failure dirty outputs (`DynComUnsafeError(OSError)` preserving signed HRESULT
  `winerror`, single-use `.take()`, auto-owned cleanup, `ExceptionGroup` when
  cleanup also fails)
- Deterministic `with` release & `weakref.finalize` fallback on `UnsafeOwnedPointer`
- PEP 517 `--emit-wheel` install, import, `importlib.resources.files(...)`
"""

from __future__ import annotations

import ctypes
from ctypes import wintypes
import gc
import json
import os
import shutil
import subprocess
import sys
import threading
import uuid
import zipfile
from pathlib import Path
from typing import Any

import pytest

from dynwinrt.com import (
    COINIT_APARTMENTTHREADED,
    ComApartment,
    DynComOwnedHandle,
)
from dynwinrt.com.abi import DynComInterface, DynComMethodSig, DynComType, DynComValue
from dynwinrt.com.unsafe import (
    DynComRawMemory,
    DynComRawOwnedComPointer,
    DynComRawPointer,
    adopt_owned_com_pointer,
)

REPO_ROOT = Path(__file__).resolve().parents[3]
PTR_SIZE = ctypes.sizeof(ctypes.c_void_p)

IID_IUNKNOWN = "00000000-0000-0000-C000-000000000046"

S_OK = 0
E_NOTIMPL = -2147467263  # 0x80004001
E_NOINTERFACE = -2147467262  # 0x80004002
E_FAIL = -2147467259  # 0x80004005
E_OUTOFMEMORY = -2147024882  # 0x8007000E

ole32 = ctypes.WinDLL("ole32", use_last_error=True)
ole32.CoTaskMemAlloc.argtypes = [ctypes.c_size_t]
ole32.CoTaskMemAlloc.restype = ctypes.c_void_p
ole32.CoTaskMemFree.argtypes = [ctypes.c_void_p]
ole32.CoTaskMemFree.restype = None

gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
gdi32.CreateBitmap.argtypes = [
    ctypes.c_int,
    ctypes.c_int,
    ctypes.c_uint,
    ctypes.c_uint,
    ctypes.c_void_p,
]
gdi32.CreateBitmap.restype = ctypes.c_void_p
gdi32.GetObjectW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_void_p]
gdi32.GetObjectW.restype = ctypes.c_int
gdi32.DeleteObject.argtypes = [ctypes.c_void_p]
gdi32.DeleteObject.restype = wintypes.BOOL

user32 = ctypes.WinDLL("user32", use_last_error=True)
user32.CreateMenu.argtypes = []
user32.CreateMenu.restype = ctypes.c_void_p
user32.IsMenu.argtypes = [ctypes.c_void_p]
user32.IsMenu.restype = wintypes.BOOL


def _resolve_win32_winmd() -> Path | None:
    env = os.environ.get("DYNWINRT_WIN32_WINMD")
    if env and Path(env).is_file():
        return Path(env)
    profile = os.environ.get("USERPROFILE")
    if profile:
        cand = (
            Path(profile)
            / ".nuget"
            / "packages"
            / "Microsoft.Windows.SDK.Win32Metadata.71.0.14-preview"
            / "Windows.Win32.winmd"
        )
        if cand.is_file():
            return cand
    return None


def _resolve_codegen_bin() -> Path:
    env_bin = os.environ.get("DYNWINRT_CODEGEN")
    if env_bin:
        cand = Path(env_bin)
        if not cand.is_file():
            raise FileNotFoundError(
                f"DYNWINRT_CODEGEN points to a missing executable: {env_bin!r}"
            )
        return cand
    for profile in ("debug", "release"):
        cand = REPO_ROOT / "target" / profile / "dynwinrt-codegen.exe"
        if cand.is_file():
            return cand
    subprocess.run(
        ["cargo", "build", "-p", "dynwinrt-codegen"],
        cwd=str(REPO_ROOT),
        check=True,
    )
    return REPO_ROOT / "target" / "debug" / "dynwinrt-codegen.exe"


def _run_in_sta(fn: Any) -> Any:
    """Run `fn()` inside a fresh STA COM apartment on a dedicated OS thread."""
    result: list[Any] = []
    error: list[BaseException] = []

    def target() -> None:
        try:
            with ComApartment(COINIT_APARTMENTTHREADED):
                result.append(fn())
        except BaseException as exc:  # noqa: BLE001
            error.append(exc)

    thread = threading.Thread(target=target)
    thread.start()
    thread.join(timeout=60)
    assert not thread.is_alive(), "STA worker thread timed out"
    if error:
        raise error[0]
    return result[0]


def _iunknown_refcount(raw_ptr: int) -> int:
    vtable_ptr = ctypes.c_void_p.from_address(raw_ptr).value
    assert vtable_ptr
    addref_addr = ctypes.c_void_p.from_address(vtable_ptr + 1 * PTR_SIZE).value
    release_addr = ctypes.c_void_p.from_address(vtable_ptr + 2 * PTR_SIZE).value
    assert addref_addr and release_addr
    proto = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
    proto(addref_addr)(raw_ptr)
    return int(proto(release_addr)(raw_ptr))


# ======================================================================
# ABI-accurate full-vtable COM fixture builder (truthful IUnknown + exact slots)
# ======================================================================


class _GUID(ctypes.Structure):
    _fields_ = [
        ("Data1", ctypes.c_uint32),
        ("Data2", ctypes.c_uint16),
        ("Data3", ctypes.c_uint16),
        ("Data4", ctypes.c_ubyte * 8),
    ]

    def to_uuid(self) -> uuid.UUID:
        return uuid.UUID(
            fields=(
                self.Data1,
                self.Data2,
                self.Data3,
                self.Data4[0],
                self.Data4[1],
                int.from_bytes(bytes(self.Data4[2:8]), "big"),
            )
        )


QI_FN = ctypes.WINFUNCTYPE(
    ctypes.c_int32, ctypes.c_void_p, ctypes.POINTER(_GUID), ctypes.POINTER(ctypes.c_void_p)
)
ADDREF_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)
RELEASE_FN = ctypes.WINFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p)


class _D2DSizeU(ctypes.Structure):
    _fields_ = [("width", ctypes.c_uint32), ("height", ctypes.c_uint32)]


class _D2DPoint2F(ctypes.Structure):
    _fields_ = [("x", ctypes.c_float), ("y", ctypes.c_float)]


def _wf(restype: Any, *argtypes: Any) -> Any:
    return ctypes.WINFUNCTYPE(restype, ctypes.c_void_p, *argtypes)


_IMALLOC_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_void_p, ctypes.c_size_t),  # 3 Alloc
    _wf(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_size_t),  # 4 Realloc
    _wf(None, ctypes.c_void_p),  # 5 Free
    _wf(ctypes.c_size_t, ctypes.c_void_p),  # 6 GetSize
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 7 DidAlloc
    _wf(None),  # 8 HeapMinimize
)

_IHOST_MALLOC_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_size_t, ctypes.c_int32, ctypes.POINTER(ctypes.c_void_p)),  # 3 Alloc
    _wf(
        ctypes.c_int32,
        ctypes.c_size_t,
        ctypes.c_int32,
        ctypes.c_void_p,
        ctypes.c_int32,
        ctypes.c_void_p,
    ),  # 4 DebugAlloc
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 5 Free
)

_IXML_READER_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 3 SetInput
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_void_p),  # 4 GetProperty
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_ssize_t),  # 5 SetProperty
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 6 Read
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 7 GetNodeType
    _wf(ctypes.c_int32),  # 8 MoveToFirstAttribute
    _wf(ctypes.c_int32),  # 9 MoveToNextAttribute
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 10 MoveToAttributeByName
    _wf(ctypes.c_int32),  # 11 MoveToElement
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 12 GetQualifiedName
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 13 GetNamespaceUri
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 14 GetLocalName
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 15 GetPrefix
    _wf(ctypes.c_int32, ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_uint32)),  # 16 GetValue
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p),  # 17 ReadValueChunk
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 18 GetBaseUri
    _wf(ctypes.c_int32),  # 19 IsDefault
    _wf(ctypes.c_int32),  # 20 IsEmptyElement
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 21 GetLineNumber
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 22 GetLinePosition
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 23 GetAttributeCount
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 24 GetDepth
    _wf(ctypes.c_int32),  # 25 IsEOF
)

_ID2D1_GDI_INTEROP_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_int32, ctypes.POINTER(ctypes.c_void_p)),  # 3 GetDC
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 4 ReleaseDC
)

_IEXTRACT_IMAGE_PROTOS: tuple[Any, ...] = (
    _wf(
        ctypes.c_int32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_void_p,
    ),  # 3 GetLocation
    _wf(ctypes.c_int32, ctypes.POINTER(ctypes.c_void_p)),  # 4 Extract
)

_IEXTRACT_ICON_W_PROTOS: tuple[Any, ...] = (
    _wf(
        ctypes.c_int32,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ),  # 3 GetIconLocation
    _wf(
        ctypes.c_int32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.c_uint32,
    ),  # 4 Extract
)

_IDXGI_OBJECT_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p),  # 3 SetPrivateData
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 4 SetPrivateDataInterface
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 5 GetPrivateData
    _wf(ctypes.c_int32, ctypes.POINTER(_GUID), ctypes.POINTER(ctypes.c_void_p)),  # 6 GetParent
)

_IDWRITE_FONT_FACE_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32),  # 3 GetType
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 4 GetFiles
    _wf(ctypes.c_uint32),  # 5 GetIndex
    _wf(ctypes.c_int32),  # 6 GetSimulations
    _wf(ctypes.c_int32),  # 7 IsSymbolFont
    _wf(None, ctypes.c_void_p),  # 8 GetMetrics
    _wf(ctypes.c_uint16),  # 9 GetGlyphCount
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_int32),  # 10 GetDesignGlyphMetrics
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p),  # 11 GetGlyphIndices
    _wf(
        ctypes.c_int32,
        ctypes.c_uint32,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_uint32),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_int32),
    ),  # 12 TryGetFontTable
    _wf(None, ctypes.c_void_p),  # 13 ReleaseFontTable
    _wf(
        ctypes.c_int32,
        ctypes.c_float,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_int32,
        ctypes.c_int32,
        ctypes.c_void_p,
    ),  # 14 GetGlyphRunOutline
    _wf(
        ctypes.c_int32,
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_int32,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ),  # 15 GetRecommendedRenderingMode
    _wf(
        ctypes.c_int32,
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ),  # 16 GetGdiCompatibleMetrics
    _wf(
        ctypes.c_int32,
        ctypes.c_float,
        ctypes.c_float,
        ctypes.c_void_p,
        ctypes.c_int32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_int32,
    ),  # 17 GetGdiCompatibleGlyphMetrics
)

_ID3D_BLOB_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_void_p),  # 3 GetBufferPointer
    _wf(ctypes.c_size_t),  # 4 GetBufferSize
)

_ID2D1_HWND_RENDER_TARGET_PROTOS: tuple[Any, ...] = (
    _wf(None, ctypes.c_void_p),  # 3 GetFactory
    _wf(ctypes.c_int32, _D2DSizeU, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p),  # 4 CreateBitmap
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 5 CreateBitmapFromWicBitmap
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 6 CreateSharedBitmap
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 7 CreateBitmapBrush
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 8 CreateSolidColorBrush
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_int32, ctypes.c_int32, ctypes.c_void_p),  # 9 CreateGradientStopCollection
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 10 CreateLinearGradientBrush
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 11 CreateRadialGradientBrush
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int32, ctypes.c_void_p),  # 12 CreateCompatibleRenderTarget
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 13 CreateLayer
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 14 CreateMesh
    _wf(None, _D2DPoint2F, _D2DPoint2F, ctypes.c_void_p, ctypes.c_float, ctypes.c_void_p),  # 15 DrawLine
    _wf(None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_float, ctypes.c_void_p),  # 16 DrawRectangle
    _wf(None, ctypes.c_void_p, ctypes.c_void_p),  # 17 FillRectangle
    _wf(None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_float, ctypes.c_void_p),  # 18 DrawRoundedRectangle
    _wf(None, ctypes.c_void_p, ctypes.c_void_p),  # 19 FillRoundedRectangle
    _wf(None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_float, ctypes.c_void_p),  # 20 DrawEllipse
    _wf(None, ctypes.c_void_p, ctypes.c_void_p),  # 21 FillEllipse
    _wf(None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_float, ctypes.c_void_p),  # 22 DrawGeometry
    _wf(None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 23 FillGeometry
    _wf(None, ctypes.c_void_p, ctypes.c_void_p),  # 24 FillMesh
    _wf(None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 25 FillOpacityMask
    _wf(None, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_float, ctypes.c_int32, ctypes.c_void_p),  # 26 DrawBitmap
    _wf(None, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int32, ctypes.c_int32),  # 27 DrawText
    _wf(None, _D2DPoint2F, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int32),  # 28 DrawTextLayout
    _wf(None, _D2DPoint2F, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int32),  # 29 DrawGlyphRun
    _wf(None, ctypes.c_void_p),  # 30 SetTransform
    _wf(None, ctypes.c_void_p),  # 31 GetTransform
    _wf(None, ctypes.c_int32),  # 32 SetAntialiasMode
    _wf(ctypes.c_int32),  # 33 GetAntialiasMode
    _wf(None, ctypes.c_int32),  # 34 SetTextAntialiasMode
    _wf(ctypes.c_int32),  # 35 GetTextAntialiasMode
    _wf(None, ctypes.c_void_p),  # 36 SetTextRenderingParams
    _wf(None, ctypes.c_void_p),  # 37 GetTextRenderingParams
    _wf(None, ctypes.c_uint64, ctypes.c_uint64),  # 38 SetTags
    _wf(None, ctypes.c_void_p, ctypes.c_void_p),  # 39 GetTags
    _wf(None, ctypes.c_void_p, ctypes.c_void_p),  # 40 PushLayer
    _wf(None),  # 41 PopLayer
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 42 Flush
    _wf(None, ctypes.c_void_p),  # 43 SaveDrawingState
    _wf(None, ctypes.c_void_p),  # 44 RestoreDrawingState
    _wf(None, ctypes.c_void_p, ctypes.c_int32),  # 45 PushAxisAlignedClip
    _wf(None),  # 46 PopAxisAlignedClip
    _wf(None, ctypes.c_void_p),  # 47 Clear
    _wf(None),  # 48 BeginDraw
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 49 EndDraw
    _wf(ctypes.c_uint64),  # 50 GetPixelFormat (8-byte D2D1_PIXEL_FORMAT in RAX/EDX:EAX; ctypes disallows Structure callback restype)
    _wf(None, ctypes.c_float, ctypes.c_float),  # 51 SetDpi
    _wf(None, ctypes.c_void_p, ctypes.c_void_p),  # 52 GetDpi
    _wf(ctypes.c_uint64),  # 53 GetSize (8-byte D2D_SIZE_F in RAX/EDX:EAX)
    _wf(ctypes.c_uint64),  # 54 GetPixelSize (8-byte D2D_SIZE_U in RAX/EDX:EAX)
    _wf(ctypes.c_uint32),  # 55 GetMaximumBitmapSize
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 56 IsSupported
    _wf(ctypes.c_int32),  # 57 CheckWindowState
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 58 Resize
    _wf(ctypes.c_void_p),  # 59 GetHwnd
)

_IPROPERTY_BAG2_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 3 Read
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p),  # 4 Write
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 5 CountProperties
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p),  # 6 GetPropertyInfo
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p),  # 7 LoadObject
)

_IWIC_BITMAP_ENCODER_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_int32),  # 3 Initialize
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 4 GetContainerFormat
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 5 GetEncoderInfo
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_void_p),  # 6 SetColorContexts
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 7 SetPalette
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 8 SetThumbnail
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 9 SetPreview
    _wf(ctypes.c_int32, ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_void_p)),  # 10 CreateNewFrame
    _wf(ctypes.c_int32),  # 11 Commit
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 12 GetMetadataQueryWriter
)

_ISDO_MACHINE2_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 3 GetTypeInfoCount
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p),  # 4 GetTypeInfo
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p),  # 5 GetIDsOfNames
    _wf(
        ctypes.c_int32,
        ctypes.c_int32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_uint16,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
    ),  # 6 Invoke
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 7 Attach
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 8 GetDictionarySDO
    _wf(ctypes.c_int32, ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 9 GetServiceSDO
    _wf(ctypes.c_int32, ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 10 GetUserSDO
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 11 GetOSType
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 12 GetDomainType
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 13 IsDirectoryAvailable
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 14 GetAttachedComputer
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 15 GetSDOSchema
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 16 GetTemplatesSDO
    _wf(ctypes.c_int32),  # 17 EnableTemplates
    _wf(
        ctypes.c_int32,
        ctypes.c_void_p,
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.POINTER(ctypes.c_void_p),
        ctypes.c_int16,
    ),  # 18 SyncConfigAgainstTemplates
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 19 ImportRemoteTemplates
    _wf(ctypes.c_int32),  # 20 Reload
)

_ISTILL_IMAGE_W_PROTOS: tuple[Any, ...] = (
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32),  # 3 Initialize
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p),  # 4 GetDeviceList
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 5 GetDeviceInfo
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_void_p),  # 6 CreateDevice
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 7 GetDeviceValue
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_uint32),  # 8 SetDeviceValue
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.POINTER(ctypes.c_uint32), ctypes.c_void_p),  # 9 GetSTILaunchInformation
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 10 RegisterLaunchApplication
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 11 UnregisterLaunchApplication
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_int32),  # 12 EnableHwNotifications
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p),  # 13 GetHwNotificationState
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 14 RefreshDeviceBus
    _wf(ctypes.c_int32, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p),  # 15 LaunchApplicationForDevice
    _wf(ctypes.c_int32, ctypes.c_void_p),  # 16 SetupDeviceParameters
    _wf(ctypes.c_int32, ctypes.c_uint32, ctypes.c_void_p),  # 17 WriteToErrorLog
)


def _make_not_impl_stub(proto: Any) -> Any:
    """Create a default unimplemented vtable stub with its exact ABI prototype."""
    restype = proto._restype_
    if restype is None:
        def stub(*_args: Any) -> None:
            return None
    elif restype is ctypes.c_int32:
        def stub(*_args: Any) -> int:
            return E_NOTIMPL
    elif isinstance(restype, type) and issubclass(restype, ctypes.Structure):
        def stub(*_args: Any) -> Any:
            return restype()
    else:
        def stub(*_args: Any) -> int:
            return 0
    return proto(stub)


def _to_uuid(value: Any) -> uuid.UUID:
    if isinstance(value, uuid.UUID):
        return value
    text = str(value)
    if text.startswith("WinGUID(") and text.endswith(")"):
        text = text[len("WinGUID(") : -1]
    return uuid.UUID(text)


class _FullVtableComObject:
    """Truthful COM object backed by a full-length vtable with exact ABI prototypes
    for every slot (including unused slots) and canonical IUnknown refcounting."""

    def __init__(
        self,
        iid_value: Any,
        slot_prototypes: tuple[Any, ...],
        slot_impls: dict[int, Any],
        extra_iids: tuple[Any, ...] = (),
    ) -> None:
        self.iid = _to_uuid(iid_value)
        self.accepted_iids = {uuid.UUID(IID_IUNKNOWN), self.iid} | {
            _to_uuid(extra) for extra in extra_iids
        }
        self.refcount = 1
        self._callbacks: list[Any] = []
        total_slots = 3 + len(slot_prototypes)
        for slot in slot_impls:
            if not (3 <= slot < total_slots):
                raise ValueError(f"slot {slot} out of range 3..{total_slots - 1}")

        def qi(
            this: int,
            riid_ptr: Any,
            ppv_ptr: Any,
        ) -> int:
            if not ppv_ptr:
                return -2147467261  # E_POINTER
            requested = riid_ptr.contents.to_uuid()
            if requested in self.accepted_iids:
                self.refcount += 1
                ppv_ptr[0] = this
                return S_OK
            ppv_ptr[0] = 0
            return E_NOINTERFACE

        def addref(_this: int) -> int:
            self.refcount += 1
            return self.refcount

        def release(_this: int) -> int:
            self.refcount -= 1
            return self.refcount

        qi_cb = QI_FN(qi)
        addref_cb = ADDREF_FN(addref)
        release_cb = RELEASE_FN(release)
        self._callbacks.extend([qi_cb, addref_cb, release_cb])

        vtbl_array = (ctypes.c_void_p * total_slots)()
        vtbl_array[0] = ctypes.cast(qi_cb, ctypes.c_void_p).value
        vtbl_array[1] = ctypes.cast(addref_cb, ctypes.c_void_p).value
        vtbl_array[2] = ctypes.cast(release_cb, ctypes.c_void_p).value
        for offset, proto in enumerate(slot_prototypes):
            slot = 3 + offset
            if slot in slot_impls:
                impl = slot_impls[slot]
                cb = impl if isinstance(impl, proto) else proto(impl)
            else:
                cb = _make_not_impl_stub(proto)
            self._callbacks.append(cb)
            vtbl_array[slot] = ctypes.cast(cb, ctypes.c_void_p).value

        self._vtbl = vtbl_array

        class _Obj(ctypes.Structure):
            _fields_ = [("lpVtbl", ctypes.c_void_p)]

        self._obj = _Obj(ctypes.addressof(self._vtbl))

    @property
    def address(self) -> int:
        return ctypes.addressof(self._obj)

    def adopt_as_com_value(self) -> DynComValue:
        # Transfer our initial +1 to DynComValue (AddRef first so fixture stays rooted if needed)
        self.refcount += 1
        return adopt_owned_com_pointer(self.address, str(self.iid))

    def adopt_as_owned_pointer(self) -> DynComRawOwnedComPointer:
        self.refcount += 1
        return DynComRawOwnedComPointer.assume_transferred(
            DynComRawPointer.from_address(self.address), str(self.iid)
        )


def test_guid_and_nullable_scalar_in_out() -> None:
    _run_in_sta(_exercise_guid_and_nullable_scalar_in_out)


def _exercise_guid_and_nullable_scalar_in_out() -> None:
    iid = "d967a0ad-83cb-4656-aed5-58facfb8a2b4"
    calls: list[tuple[bool, bool, bool]] = []

    def update(_this: int, required: Any, position: Any, optional: Any) -> int:
        calls.append((bool(required), bool(position), bool(optional)))
        if not required or required.contents.to_uuid() != uuid.UUID(iid):
            return E_FAIL
        required[0] = _GUID.from_buffer_copy(uuid.UUID(IID_IUNKNOWN).bytes_le)
        if position:
            position[0] += 1
        if optional:
            if optional.contents.to_uuid() != uuid.UUID(IID_IUNKNOWN):
                return E_FAIL
            optional[0] = _GUID.from_buffer_copy(uuid.UUID(iid).bytes_le)
        return S_OK

    guid = ctypes.POINTER(_GUID)
    slot = _wf(ctypes.c_int32, guid, ctypes.POINTER(ctypes.c_int64), guid)
    obj = _FullVtableComObject(iid, (slot,), {3: update})
    with obj.adopt_as_com_value() as receiver:
        sig = (
            DynComMethodSig()
            .add_in_out(DynComType.guid())
            .add_nullable_in_out(DynComType.i64())
            .add_nullable_in_out(DynComType.guid())
        )
        iface = DynComInterface.register_iunknown("Test.IInOut", iid)
        method = iface.add_method_at(3, "Update", sig).method(3)
        required = DynComValue.from_guid(iid)
        absent = method.invoke_all(
            receiver, [required, DynComValue.null_value(), DynComValue.null_value()]
        )
        assert absent[0].to_guid().to_string().upper() == IID_IUNKNOWN
        assert absent[1].is_null() and absent[2].is_null()
        present = method.invoke_all(
            receiver, [required, DynComValue.from_i64(-1), DynComValue.from_guid(IID_IUNKNOWN)]
        )
        assert present[1].to_int() == 0
        assert present[2].to_guid().to_string().lower() == iid
        with pytest.raises((ValueError, OSError), match="cannot be null"):
            method.invoke_all(receiver, [DynComValue.null_value() for _ in range(3)])
        assert calls == [(True, False, False), (True, True, True)]
    assert obj.refcount == 1


# ======================================================================
# Session-scoped generated Python `*Unsafe` fixture
# ======================================================================


@pytest.fixture(scope="module")
def generated_unsafe_pkg(tmp_path_factory: pytest.TempPathFactory) -> Path:
    winmd = _resolve_win32_winmd()
    if winmd is None:
        pytest.skip("Windows.Win32.winmd not found (set DYNWINRT_WIN32_WINMD)")

    codegen = _resolve_codegen_bin()
    out_dir = tmp_path_factory.mktemp("py_unsafe_e2e")
    targets = [
        "Windows.Win32.System.Com.IMalloc",
        "Windows.Win32.AI.MachineLearning.WinML.IWinMLEvaluationContext",
        "Windows.Win32.System.ClrHosting.IHostMalloc",
        "Windows.Win32.Graphics.Dxgi.IDXGIObject",
        "Windows.Win32.Graphics.DirectWrite.IDWriteFontFace",
        "Windows.Win32.Graphics.Direct2D.ID2D1GdiInteropRenderTarget",
        "Windows.Win32.Graphics.Direct2D.ID2D1HwndRenderTarget",
        "Windows.Win32.Graphics.Direct3D.ID3DBlob",
        "Windows.Win32.Graphics.Imaging.IWICBitmapEncoder",
        "Windows.Win32.NetworkManagement.NetworkPolicyServer.ISdoMachine2",
        "Windows.Win32.Devices.Fax.IStillImageW",
        "Windows.Win32.Data.Xml.XmlLite.IXmlReader",
        "Windows.Win32.UI.Shell.IExtractImage",
        "Windows.Win32.UI.Shell.IExtractIconW",
    ]
    res = subprocess.run(
        [
            str(codegen),
            "generate",
            "--winmd",
            str(winmd),
            "--class-name",
            ",".join(targets),
            "--lang",
            "py",
            "--emit-wheel",
            "--output",
            str(out_dir),
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, f"codegen failed:\n{res.stdout}\n{res.stderr}"

    # Expose `out_dir` on sys.path under an isolated alias package via sys.path.
    sys.path.insert(0, str(out_dir))
    yield out_dir
    if str(out_dir) in sys.path:
        sys.path.remove(str(out_dir))
    for mod_name in list(sys.modules):
        if mod_name == "com" or mod_name.startswith("com."):
            del sys.modules[mod_name]


# ======================================================================
# 1. Lazy index isolation, read-only .support, and runtime exports
# ======================================================================


def test_lazy_index_isolation_and_readonly_support(generated_unsafe_pkg: Path) -> None:
    import com
    import com.unsafe as cu

    assert "IMalloc" in com.__all__
    assert "unsafe" not in com.__all__
    assert not any("Unsafe" in name for name in com.__all__)

    for sym in (
        "PointerOutput",
        "HandleOutput",
        "InterfaceReplacement",
        "UnsafeOwnedMemoryView",
        "UnsafeOwnedPointer",
        "UnsafeInterfaceReplacementResult",
        "UnsafeFailedHandle",
        "UnsafeFailureOutput",
        "DynComUnsafeError",
        "DynComUnsafeExceptionGroup",
        "IHostMallocUnsafe",
        "ID3DBlobUnsafe",
        "IDWriteFontFaceUnsafe",
    ):
        assert sym in cu.__all__
        assert getattr(cu, sym) is not None

    with pytest.raises(AttributeError):
        _ = getattr(cu, "NonExistentUnsafeSymbol")

    # `.support` is deeply frozen, matches support.json schemaVersion dynamically,
    # and is readable without disk access.
    support_doc = json.loads(
        (generated_unsafe_pkg / "com" / "unsafe" / "support.json").read_text(encoding="utf-8")
    )
    expected_schema = support_doc["schemaVersion"]
    assert expected_schema == 14

    sup = cu.ID3DBlobUnsafe.support
    assert sup["schemaVersion"] == expected_schema
    assert sup["interfaceName"] == "Windows.Win32.Graphics.Direct3D.ID3DBlob"
    assert isinstance(sup["methods"], tuple)
    with pytest.raises(TypeError):
        sup["schemaVersion"] = 999  # type: ignore[index]

    # Direct construction of *Unsafe classes and factory-only runtime types fails closed.
    with pytest.raises(TypeError):
        cu.ID3DBlobUnsafe()  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        cu.PointerOutput()  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        cu.HandleOutput()  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        cu.UnsafeOwnedMemoryView()  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        cu.UnsafeFailedHandle()  # type: ignore[call-arg]


def test_resolve_codegen_bin_honors_env_and_fails_if_invalid(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
) -> None:
    fake_exe = tmp_path / "custom-dynwinrt-codegen.exe"
    fake_exe.write_bytes(b"")
    monkeypatch.setenv("DYNWINRT_CODEGEN", str(fake_exe))
    assert _resolve_codegen_bin() == fake_exe

    missing_exe = tmp_path / "does-not-exist-codegen.exe"
    monkeypatch.setenv("DYNWINRT_CODEGEN", str(missing_exe))
    with pytest.raises(FileNotFoundError, match="DYNWINRT_CODEGEN"):
        _resolve_codegen_bin()


def test_unsafe_owned_pointer_retryable_release_and_weakref_finalizer(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt

    # 1. Failing cleanup keeps `.released == False` and finalizer attached for retry;
    #    succeeding retry detaches finalizer and makes subsequent release() idempotent.
    attempts = [0]

    def flaky_cleanup(_ptr: DynComRawPointer) -> None:
        attempts[0] += 1
        if attempts[0] == 1:
            raise OSError("transient cleanup failure")

    owned = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.null(),
        "co_task_mem",
        flaky_cleanup,
    )
    with pytest.raises(OSError, match="transient cleanup failure"):
        owned.release()
    assert not owned.released
    assert object.__getattribute__(owned, "_finalizer").alive

    owned.release()
    assert owned.released
    assert not object.__getattribute__(owned, "_finalizer").alive
    owned.release()
    assert attempts[0] == 2

    # 2. Static module-level finalizer runs on GC without retaining `self` even after
    #    an earlier explicit release() failure left the finalizer attached.
    gc_calls = [0]

    def fail_then_gc(_ptr: DynComRawPointer) -> None:
        gc_calls[0] += 1
        if gc_calls[0] == 1:
            raise OSError("first release fails")

    orphan = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.null(),
        "co_task_mem",
        fail_then_gc,
    )
    with pytest.raises(OSError, match="first release fails"):
        orphan.release()
    assert not orphan.released
    del orphan
    gc.collect()
    assert gc_calls[0] == 2


def test_unsafe_owned_memory_view_gc_anchoring_invalidation_and_dispatch_lease(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt
    from com.unsafe import (
        IHostMallocUnsafe,
        IStillImageWUnsafe,
        UnsafeOwnedMemoryView,
    )

    # (a) GC anchoring: `v = owned.view(...); sub = v.slice(...); del owned; gc.collect()`
    #     keeps the native allocation live until BOTH `v` and `sub` are dropped!
    freed = [0]
    raw_block = ole32.CoTaskMemAlloc(64)
    assert raw_block
    ctypes.memmove(raw_block, b"ANCHORED_VIEW_OK", 16)

    def tracked_free(ptr: DynComRawPointer) -> None:
        freed[0] += 1
        ole32.CoTaskMemFree(ptr.address)

    owned: Any = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.from_address(raw_block),
        "co_task_mem",
        tracked_free,
    )
    view = owned.view(64, 8)
    assert isinstance(view, UnsafeOwnedMemoryView)
    sub = view.slice(0, 16, 8)
    assert isinstance(sub, UnsafeOwnedMemoryView)

    del owned
    gc.collect()
    assert freed[0] == 0, "owner finalizer must NOT run while a view is still reachable"
    assert not view.is_released
    assert not sub.is_released
    assert view.read_bytes(0, 16) == b"ANCHORED_VIEW_OK"
    assert sub.read_bytes(0, 16) == b"ANCHORED_VIEW_OK"

    del view
    gc.collect()
    assert freed[0] == 0, "owner finalizer must NOT run while a sliced view is still reachable"
    assert sub.read_bytes(0, 16) == b"ANCHORED_VIEW_OK"

    del sub
    gc.collect()
    assert freed[0] == 1, "owner finalizer must run once all views and owner are dropped"

    # (a2) Detached `ptr = owned.view(64, 8).pointer(0); del owned; gc.collect()`
    #      must STILL invalidate `ptr`'s underlying Arc<RawAllocation> BEFORE native free!
    detached_freed = [0]
    raw_block_det = ole32.CoTaskMemAlloc(64)
    assert raw_block_det
    detached_ptr_box: list[DynComRawPointer] = []

    def detached_free(ptr: DynComRawPointer) -> None:
        # `ptr` derived from `owned.view(...).pointer(0)` must ALREADY be invalidated
        # before the native allocation is freed!
        with pytest.raises(RuntimeError):
            _ = detached_ptr_box[0].address
        detached_freed[0] += 1
        ole32.CoTaskMemFree(ptr.address)

    owned_det: Any = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.from_address(raw_block_det),
        "co_task_mem",
        detached_free,
    )
    detached_ptr = owned_det.view(64, 8).pointer(0)
    detached_ptr_box.append(detached_ptr)
    assert detached_ptr.address == raw_block_det
    del owned_det
    gc.collect()
    assert detached_freed[0] == 1
    with pytest.raises(RuntimeError):
        _ = detached_ptr.address
    with pytest.raises(RuntimeError):
        _ = detached_ptr.to_value()

    # (b) Explicit `owned.release()` invalidates all derived views, slices, AND derived pointers BEFORE native free!
    raw_block2 = ole32.CoTaskMemAlloc(32)
    assert raw_block2
    ctypes.memmove(raw_block2, b"INVALIDATE_TEST!", 16)
    free_order: list[str] = []

    def ordered_free(ptr: DynComRawPointer) -> None:
        assert v2.is_released and sub2.is_released, "views must be invalidated BEFORE native free"
        with pytest.raises(RuntimeError):
            _ = p2.address
        free_order.append("freed")
        ole32.CoTaskMemFree(ptr.address)

    owned2 = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.from_address(raw_block2),
        "co_task_mem",
        ordered_free,
    )
    v2 = owned2.view(32, 8)
    sub2 = v2.slice(0, 16, 8)
    p2 = v2.pointer(0)
    assert v2.read_bytes(0, 16) == b"INVALIDATE_TEST!"
    assert p2.address == raw_block2
    owned2.release()
    assert free_order == ["freed"]
    assert v2.is_released
    assert sub2.is_released
    with pytest.raises(RuntimeError):
        v2.read_bytes(0, 16)
    with pytest.raises(RuntimeError):
        sub2.read_bytes(0, 16)
    with pytest.raises(RuntimeError):
        _ = p2.address

    # (c) `with owned.view(...) as v:` releases view deterministically while leaving `owned` live.
    raw_block3 = ole32.CoTaskMemAlloc(16)
    assert raw_block3
    ctypes.memmove(raw_block3, b"WITH_VIEW_OK1234", 16)
    with rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.from_address(raw_block3),
        "co_task_mem",
        lambda p: ole32.CoTaskMemFree(p.address),
    ) as owned3:
        with owned3.view(16, 8) as scoped_view:
            assert scoped_view.read_bytes(0, 16) == b"WITH_VIEW_OK1234"
            assert not scoped_view.is_released
        assert scoped_view.is_released
        assert not owned3.released
        # Inline ergonomic pattern works directly inside `with owned:`!
        assert owned3.view(16, 8).read_bytes(0, 16) == b"WITH_VIEW_OK1234"

    # (d) Passing an `UnsafeOwnedMemoryView` into a generated `*Unsafe` call pins the owner
    #     across dispatch (re-entrant `owned.release()` AND `view.release()` fail closed mid-call!).
    def worker() -> None:
        reentrant_owner_err: list[Exception] = []
        reentrant_view_err: list[Exception] = []
        active_owned: list[Any] = []
        active_view: list[Any] = []

        def on_launch(_this: int, p_dev: int, p_evt_code: Any, p_evt_name: int) -> int:
            try:
                active_owned[0].release()
            except RuntimeError as exc:
                reentrant_owner_err.append(exc)
            try:
                active_view[0].release()
            except RuntimeError as exc:
                reentrant_view_err.append(exc)
            dev_utf16 = "ViewDev\0".encode("utf-16-le")
            evt_utf16 = "ViewEvt\0".encode("utf-16-le")
            ctypes.memmove(p_dev, dev_utf16, len(dev_utf16))
            ctypes.memmove(p_evt_name, evt_utf16, len(evt_utf16))
            if p_evt_code:
                p_evt_code[0] = 77
            return S_OK

        def on_alloc(_this: int, cb: int, _crit: int, pp_mem: Any) -> int:
            p = ole32.CoTaskMemAlloc(cb)
            assert p
            ctypes.memset(p, 0, cb)
            pp_mem[0] = p
            return S_OK

        hm_fixture = _FullVtableComObject(
            str(IHostMallocUnsafe.IID),
            _IHOST_MALLOC_PROTOS,
            {3: on_alloc},
        )
        sti_fixture = _FullVtableComObject(
            str(IStillImageWUnsafe.IID),
            _ISTILL_IMAGE_W_PROTOS,
            {9: on_launch},
        )
        hm_raw = hm_fixture.adopt_as_com_value()
        sti_raw = sti_fixture.adopt_as_com_value()
        try:
            with (
                IHostMallocUnsafe.from_value(hm_raw) as hm,
                IStillImageWUnsafe.from_value(sti_raw) as sti,
                hm.alloc(256, 0, ownership="co_task_mem") as dev_owned,
                hm.alloc(256, 0, ownership="co_task_mem") as evt_owned,
                DynComRawMemory.allocate(4, 4) as code_mem,
            ):
                dev_view = dev_owned.view(256, 2)
                evt_view = evt_owned.view(256, 2)
                active_owned.append(dev_owned)
                active_view.append(dev_view)
                sti.get_sti_launch_information(dev_view, code_mem, evt_view)
                assert len(reentrant_owner_err) == 1
                assert len(reentrant_view_err) == 1
                assert code_mem.read_u32(0) == 77
                assert dev_view.read_bytes(0, 16).decode("utf-16-le") == "ViewDev\0"
                assert evt_view.read_bytes(0, 16).decode("utf-16-le") == "ViewEvt\0"
                dev_view.release()
                evt_view.release()
        finally:
            sti_raw.release()
            hm_raw.release()

    _run_in_sta(worker)


def test_unsafe_failure_output_no_pointer_and_concurrent_take(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt

    failure_out = rt.UnsafeFailureOutput(
        rt._TOKEN,
        "ppMem",
        "raw",
        DynComRawPointer.from_address(0x12345678),
    )
    assert not hasattr(failure_out, "pointer"), "UnsafeFailureOutput must not expose .pointer"
    assert failure_out.parameter == "ppMem"
    assert failure_out.mode == "raw"
    assert failure_out.address == 0x12345678
    assert not failure_out.is_null
    assert not failure_out.claimed

    # 8 concurrent threads race on `.take()` -> exactly ONE winner!
    n_threads = 8
    barrier = threading.Barrier(n_threads)
    winners: list[DynComRawPointer] = []
    losers: list[RuntimeError] = []
    lock = threading.Lock()

    def racer() -> None:
        barrier.wait()
        try:
            ptr = failure_out.take()
            with lock:
                winners.append(ptr)
        except RuntimeError as exc:
            with lock:
                losers.append(exc)

    threads = [threading.Thread(target=racer) for _ in range(n_threads)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=10)
        assert not t.is_alive()

    assert len(winners) == 1
    assert winners[0].address == 0x12345678
    assert len(losers) == n_threads - 1
    assert failure_out.claimed
    assert failure_out.address == 0x12345678


def test_release_extracted_preserves_failure_output_and_detaches_finalizer(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt

    cleanup_calls = [0]
    raw_block = ole32.CoTaskMemAlloc(32)
    assert raw_block

    def failing_cleanup(_ptr: DynComRawPointer) -> None:
        cleanup_calls[0] += 1
        raise OSError("simulated cleanup failure")

    owned = rt.UnsafeOwnedPointer(
        rt._TOKEN,
        DynComRawPointer.from_address(raw_block),
        "co_task_mem",
        failing_cleanup,
    )
    recovered: list[Any] = []
    with pytest.raises(OSError, match="simulated cleanup failure"):
        rt.release_extracted(None, owned, recovered)

    assert cleanup_calls[0] == 1
    assert len(recovered) == 1
    rec = recovered[0]
    assert rec.mode == "co_task_mem"
    assert rec.address == raw_block
    assert not rec.claimed
    assert not hasattr(rec, "pointer")

    # Dropping the discarded UnsafeOwnedPointer must NOT invoke failing_cleanup a second time
    # because ownership was handed off to `UnsafeFailureOutput`!
    del owned
    gc.collect()
    assert cleanup_calls[0] == 1

    taken = rec.take()
    assert taken.address == raw_block
    assert rec.claimed
    ole32.CoTaskMemFree(taken.address)


def test_derived_pointer_dispatch_lease_blocks_reentrant_owner_and_view_release(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt
    from com.unsafe import IHostMallocUnsafe
    from dynwinrt.com.abi import DynComInterface, DynComMethodSig, DynComType
    from dynwinrt.com.unsafe import DynComRaw

    def worker() -> None:
        freed = [0]
        raw_block = ole32.CoTaskMemAlloc(64)
        assert raw_block

        def tracked_free(ptr: DynComRawPointer) -> None:
            freed[0] += 1
            ole32.CoTaskMemFree(ptr.address)

        owned = rt.UnsafeOwnedPointer(
            rt._TOKEN,
            DynComRawPointer.from_address(raw_block),
            "co_task_mem",
            tracked_free,
        )
        view = owned.view(64, 8)
        derived_ptr = view.pointer(0)
        slice_ptr = view.slice(8, 16, 8).pointer(0)

        owner_errs: list[RuntimeError] = []
        view_errs: list[RuntimeError] = []
        seen_addrs: list[int] = []

        def on_free(_this: int, p_mem: int) -> int:
            seen_addrs.append(p_mem)
            # Re-entrant release of BOTH `owned` and `view` MUST fail closed while
            # the native call holds an active RawInvocationLease via `derived_ptr` / `slice_ptr`!
            try:
                owned.release()
            except RuntimeError as exc:
                owner_errs.append(exc)
            try:
                view.release()
            except RuntimeError as exc:
                view_errs.append(exc)
            assert freed[0] == 0
            return S_OK

        hm_fixture = _FullVtableComObject(
            str(IHostMallocUnsafe.IID),
            _IHOST_MALLOC_PROTOS,
            {5: on_free},
        )
        hm_raw = hm_fixture.adopt_as_com_value()
        try:
            with IHostMallocUnsafe.from_value(hm_raw) as hm:
                # 1. Passing derived `view.pointer(0)` directly to a generated `*Unsafe` method!
                hm.free(derived_ptr)
                assert seen_addrs == [raw_block]
                assert len(owner_errs) == 1
                assert len(view_errs) == 1
                assert freed[0] == 0
                assert not owned.released

                # 2. Passing derived `slice.pointer(0).to_value()` directly to `DynComMethodHandle.invoke`!
                iface = DynComInterface("IHostMallocLeaseProbe", IHostMallocUnsafe.IID)
                iface = iface.add_method_at(
                    5, "free", DynComMethodSig().add_in(DynComType.data_pointer()).hresult()
                )
                iface.method(5).invoke(hm.raw_value, [slice_ptr.to_value()])
                assert seen_addrs == [raw_block, raw_block + 8]
                assert len(owner_errs) == 2
                assert len(view_errs) == 2
                assert freed[0] == 0

            # Once all native calls return, `owned.release()` succeeds and invalidates all pointers!
            owned.release()
            assert freed[0] == 1
            assert owned.released
            assert view.is_released
            with pytest.raises(RuntimeError):
                _ = derived_ptr.address
            with pytest.raises(RuntimeError):
                _ = slice_ptr.address
        finally:
            hm_raw.release()

    _run_in_sta(worker)


def test_cross_thread_gc_finalization_invalidates_derived_pointers_without_error(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt
    from com.unsafe import IHostMallocUnsafe

    unraisable_errors: list[Any] = []
    orig_hook = sys.unraisablehook

    def capture_unraisable(args: Any) -> None:
        unraisable_errors.append(args)

    sys.unraisablehook = capture_unraisable
    try:
        # (a) Drop last ref to `owned` on a DIFFERENT OS thread while derived `view.pointer(0)`
        #     and `slice.pointer(0)` survive on the creator thread -> cleanly invalidates both
        #     and invokes cleanup without raising in the weakref finalizer!
        freed = [0]
        raw_block = ole32.CoTaskMemAlloc(64)
        assert raw_block

        def tracked_free(ptr: DynComRawPointer) -> None:
            freed[0] += 1
            ole32.CoTaskMemFree(ptr.address)

        owned: Any = rt.UnsafeOwnedPointer(
            rt._TOKEN,
            DynComRawPointer.from_address(raw_block),
            "co_task_mem",
            tracked_free,
        )
        derived_ptr = owned.view(64, 8).pointer(0)
        slice_ptr = owned.view(64, 8).slice(8, 16, 8).pointer(0)
        assert derived_ptr.address == raw_block
        assert slice_ptr.address == raw_block + 8

        handoff: list[Any] = [owned]
        del owned

        def drop_on_foreign_thread() -> None:
            handoff.clear()
            gc.collect()

        t = threading.Thread(target=drop_on_foreign_thread)
        t.start()
        t.join(timeout=15)
        assert not t.is_alive()

        assert unraisable_errors == [], f"finalizer raised unraisable error: {unraisable_errors}"
        assert freed[0] == 1
        with pytest.raises(RuntimeError):
            _ = derived_ptr.address
        with pytest.raises(RuntimeError):
            _ = slice_ptr.address

        # (b) Cross-thread GC finalization while an active native call holds a lease on
        #     `derived_ptr` MUST NOT free native memory!
        def leased_worker() -> None:
            leased_freed = [0]
            raw_block2 = ole32.CoTaskMemAlloc(64)
            assert raw_block2

            def tracked_free2(ptr: DynComRawPointer) -> None:
                leased_freed[0] += 1
                ole32.CoTaskMemFree(ptr.address)

            owned2: Any = rt.UnsafeOwnedPointer(
                rt._TOKEN,
                DynComRawPointer.from_address(raw_block2),
                "co_task_mem",
                tracked_free2,
            )
            derived_ptr2 = owned2.view(64, 8).pointer(0)
            handoff2: list[Any] = [owned2]
            del owned2

            def on_free_during_foreign_gc(_this: int, _p_mem: int) -> int:
                def drop_while_leased() -> None:
                    handoff2.clear()
                    gc.collect()

                bg = threading.Thread(target=drop_while_leased)
                bg.start()
                bg.join(timeout=15)
                assert not bg.is_alive()
                # Finalizer MUST see the active RawInvocationLease and refuse to free!
                assert leased_freed[0] == 0
                return S_OK

            hm_fixture = _FullVtableComObject(
                str(IHostMallocUnsafe.IID),
                _IHOST_MALLOC_PROTOS,
                {5: on_free_during_foreign_gc},
            )
            hm_raw = hm_fixture.adopt_as_com_value()
            try:
                with IHostMallocUnsafe.from_value(hm_raw) as hm:
                    hm.free(derived_ptr2)
                assert leased_freed[0] == 0
            finally:
                hm_raw.release()
                # Manually free the intentionally retained allocation once the lease dropped.
                ole32.CoTaskMemFree(raw_block2)

        _run_in_sta(leased_worker)
        assert unraisable_errors == [], f"finalizer raised unraisable error: {unraisable_errors}"
    finally:
        sys.unraisablehook = orig_hook


def test_multi_output_failed_handle_single_owner_transfer_and_retry(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt
    from com.unsafe import (
        DynComUnsafeError,
        DynComUnsafeExceptionGroup,
        HandleOutput,
        IExtractIconWUnsafe,
        UnsafeFailedHandle,
    )
    from dynwinrt.com.unsafe import adopt_owned_handle

    # (a) Real generated multi-output handle method (`IExtractIconWUnsafe.extract`):
    #     output #1 (`phicon_large`) adopts a `DynComOwnedHandle`, output #2 (`phicon_small`)
    #     is null (`nullable=False`) -> rollback calls `phicon_large.release()` which fails ->
    #     single-owner `UnsafeFailedHandle` preserved on `.failed_handles` (NEVER a raw pointer!).
    def worker() -> None:
        def on_extract(
            _this: int,
            _psz_file: int,
            _idx: int,
            phicon_large: Any,
            phicon_small: Any,
            _icon_size: int,
        ) -> int:
            phicon_large[0] = 0xDEADBEEF
            phicon_small[0] = 0
            return S_OK

        icon_fixture = _FullVtableComObject(
            str(IExtractIconWUnsafe.IID),
            _IEXTRACT_ICON_W_PROTOS,
            {4: on_extract},
        )
        icon_raw = icon_fixture.adopt_as_com_value()
        file_buf = ctypes.create_unicode_buffer("shell32.dll")
        try:
            with IExtractIconWUnsafe.from_value(icon_raw) as extractor:
                with pytest.raises(DynComUnsafeExceptionGroup) as eg_info:
                    extractor.extract(
                        DynComRawPointer.from_address(ctypes.addressof(file_buf)),
                        0,
                        32,
                        phicon_large=HandleOutput.owned("DestroyIcon"),
                        phicon_small=HandleOutput.owned("DestroyIcon", nullable=False),
                    )
                eg = eg_info.value
                assert isinstance(eg, ExceptionGroup)
                assert len(eg.exceptions) == 2
                assert isinstance(eg.exceptions[0], DynComUnsafeError)
                # No fabricated raw pointer claimant!
                assert eg.unsafe_outputs == ()
                assert eg.exceptions[0].unsafe_outputs == ()
                # Single-owner UnsafeFailedHandle preserves the original DynComOwnedHandle!
                assert len(eg.failed_handles) == 1
                assert eg.exceptions[0].failed_handles == eg.failed_handles
                fh = eg.failed_handles[0]
                assert isinstance(fh, UnsafeFailedHandle)
                assert fh.parameter == "phiconLarge"
                assert fh.cleanup == "DestroyIcon"
                assert fh.value == 0xDEADBEEF
                assert not fh.claimed
                assert not hasattr(fh, "pointer")
                taken = fh.take()
                assert isinstance(taken, DynComOwnedHandle)
                assert taken.value == 0xDEADBEEF
                assert taken.cleanup_kind == "DestroyIcon"
                assert fh.claimed
                with pytest.raises(RuntimeError, match="already been taken"):
                    fh.take()
        finally:
            icon_raw.release()

    _run_in_sta(worker)

    # (b) Real retryable Win32 handle (`HMENU` via `CreateMenu`/`DestroyMenu`, thread-affine):
    #     rollback fails on a foreign thread, transfers the EXACT single `DynComOwnedHandle`
    #     once (concurrent `.take()` race has exactly 1 winner), and owner-thread retry destroys it!
    hmenu = user32.CreateMenu()
    assert hmenu
    assert user32.IsMenu(hmenu)
    owned_menu = adopt_owned_handle(hmenu, "DestroyMenu")
    captured_group: list[Any] = []

    def fail_rollback_on_foreign_thread() -> None:
        unsafe_outs: list[Any] = []
        failed_handles: list[Any] = []
        cleanup_errs: list[BaseException] = []
        try:
            rt.release_extracted(None, owned_menu, unsafe_outs, failed_handles)
        except BaseException as exc:
            cleanup_errs.append(exc)
        primary = rt.attach_unsafe_outputs(
            RuntimeError("sibling output extraction failed"),
            unsafe_outs,
            failed_handles,
        )
        captured_group.append(
            rt.combine_cleanup_errors(
                primary,
                cleanup_errs,
                "Multi-output handle rollback failed",
                unsafe_outs,
                failed_handles,
            )
        )

    ft = threading.Thread(target=fail_rollback_on_foreign_thread)
    ft.start()
    ft.join(timeout=15)
    assert not ft.is_alive()

    eg2 = captured_group[0]
    assert isinstance(eg2, DynComUnsafeExceptionGroup)
    assert eg2.unsafe_outputs == ()
    assert len(eg2.failed_handles) == 1
    fh2 = eg2.failed_handles[0]
    assert fh2.cleanup == "DestroyMenu"
    assert fh2.value == hmenu
    assert fh2.value != 0
    assert not fh2.claimed

    # 8 concurrent threads race on `fh2.take()` -> exactly ONE winner receiving `owned_menu`!
    n_threads = 8
    barrier = threading.Barrier(n_threads)
    winners: list[DynComOwnedHandle] = []
    losers: list[RuntimeError] = []
    lock = threading.Lock()

    def racer() -> None:
        barrier.wait()
        try:
            h = fh2.take()
            with lock:
                winners.append(h)
        except RuntimeError as exc:
            with lock:
                losers.append(exc)

    threads = [threading.Thread(target=racer) for _ in range(n_threads)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(timeout=10)
        assert not t.is_alive()

    assert len(winners) == 1
    assert len(losers) == n_threads - 1
    assert winners[0] is owned_menu
    assert fh2.claimed
    assert not owned_menu.is_released

    # Retry cleanup on the owning thread -> succeeds cleanly and destroys the real HMENU!
    winners[0].release()
    assert owned_menu.is_released
    assert user32.IsMenu(hmenu) == 0


def test_safe_array_apartment_guard_blocks_wrong_thread_exited_thread_and_apartment_change(
    generated_unsafe_pkg: Path,
) -> None:
    import com.unsafe._runtime as rt
    from dynwinrt.com import COINIT_MULTITHREADED

    # 1. Producing thread creates a `safe_array` UnsafeOwnedPointer inside an STA and exits;
    #    a different thread (even in a fresh STA) cannot release OR finalize it!
    destroy_calls = [0]

    def fake_safe_array_destroy(_ptr: DynComRawPointer) -> None:
        destroy_calls[0] += 1

    produced: list[Any] = []

    def producer() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            owner = rt.UnsafeOwnedPointer(
                rt._TOKEN,
                DynComRawPointer.from_address(0x5A5A5A5A),
                "safe_array",
                fake_safe_array_destroy,
            )
            guard = object.__getattribute__(owner, "_state").apartment_guard
            assert guard.matches_current()
            produced.append(owner)

    pt = threading.Thread(target=producer)
    pt.start()
    pt.join(timeout=15)
    assert not pt.is_alive()

    foreign_errors: list[RuntimeError] = []

    def foreign_consumer() -> None:
        with ComApartment(COINIT_APARTMENTTHREADED):
            owner = produced.pop()
            guard = object.__getattribute__(owner, "_state").apartment_guard
            assert not guard.matches_current()
            try:
                owner.release()
            except RuntimeError as exc:
                foreign_errors.append(exc)
            assert not owner.released
            assert destroy_calls[0] == 0
            # Dropping on foreign thread runs weakref.finalize, which MUST skip SafeArrayDestroy!
            del owner
            gc.collect()

    ct = threading.Thread(target=foreign_consumer)
    ct.start()
    ct.join(timeout=15)
    assert not ct.is_alive()
    assert len(foreign_errors) == 1
    assert destroy_calls[0] == 0

    # 2. Same thread exits its STA and enters uninitialized / MTA / a new STA ->
    #    `matches_current()` becomes False and `SafeArrayDestroy` is NOT invoked!
    same_thread_destroy = [0]

    def fake_safe_array_destroy2(_ptr: DynComRawPointer) -> None:
        same_thread_destroy[0] += 1

    same_thread_errors: list[Exception] = []

    def apartment_switcher() -> None:
        try:
            with ComApartment(COINIT_APARTMENTTHREADED):
                owner = rt.UnsafeOwnedPointer(
                    rt._TOKEN,
                    DynComRawPointer.from_address(0x6B6B6B6B),
                    "safe_array",
                    fake_safe_array_destroy2,
                )
                guard = object.__getattribute__(owner, "_state").apartment_guard
                assert guard.matches_current()

            # Outside the original STA (uninitialized)
            assert not guard.matches_current()
            with pytest.raises(RuntimeError, match="owning COM apartment"):
                owner.release()
            assert same_thread_destroy[0] == 0

            # Re-initialized into MTA on the SAME thread
            with ComApartment(COINIT_MULTITHREADED):
                assert not guard.matches_current()
                with pytest.raises(RuntimeError, match="owning COM apartment"):
                    owner.release()
                assert same_thread_destroy[0] == 0

            # Re-initialized into a NEW STA epoch on the SAME thread
            with ComApartment(COINIT_APARTMENTTHREADED):
                assert not guard.matches_current()
                with pytest.raises(RuntimeError, match="owning COM apartment"):
                    owner.release()
                assert same_thread_destroy[0] == 0

                # Dropping in the new STA epoch MUST NOT call SafeArrayDestroy either!
                del owner
                gc.collect()
                assert same_thread_destroy[0] == 0

            # Positive check: releasing inside the SAME STA succeeds cleanly!
            ok_calls = [0]
            with ComApartment(COINIT_APARTMENTTHREADED):
                with rt.UnsafeOwnedPointer(
                    rt._TOKEN,
                    DynComRawPointer.from_address(0x7C7C7C7C),
                    "safe_array",
                    lambda _p: ok_calls.__setitem__(0, ok_calls[0] + 1) if ok_calls else None,
                ) as ok_owner:
                    assert object.__getattribute__(ok_owner, "_state").apartment_guard.matches_current()
                assert ok_calls[0] == 1
        except BaseException as exc:  # noqa: BLE001
            same_thread_errors.append(exc)  # type: ignore[arg-type]

    st = threading.Thread(target=apartment_switcher)
    st.start()
    st.join(timeout=15)
    assert not st.is_alive()
    assert same_thread_errors == [], same_thread_errors
    assert same_thread_destroy[0] == 0


# ======================================================================
# 2. Single output (raw, co_task_mem, nullable, slot, weakref.finalize,
#    failure dirty output .take() & DynComUnsafeError winerror)
# ======================================================================


def test_host_malloc_single_output_owned_pointer_and_failure_outputs(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        DynComUnsafeError,
        IHostMallocUnsafe,
        UnsafeOwnedPointer,
    )

    def worker() -> None:
        alloc_calls = [0]
        freed_addrs: list[int] = []
        mode = ["ok_cotaskmem"]
        dirty_block = [0]

        def on_alloc(_this: int, cb: int, _crit: int, pp_mem: Any) -> int:
            alloc_calls[0] += 1
            if mode[0] == "ok_cotaskmem":
                p = ole32.CoTaskMemAlloc(cb)
                assert p
                ctypes.memmove(p, b"DYNWINRT"[:cb], min(cb, 8))
                pp_mem[0] = p
                return S_OK
            if mode[0] == "ok_null":
                pp_mem[0] = 0
                return S_OK
            if mode[0] == "fail_dirty_raw":
                p = ole32.CoTaskMemAlloc(cb)
                assert p
                dirty_block[0] = p
                pp_mem[0] = p
                return E_OUTOFMEMORY
            if mode[0] == "fail_dirty_cotaskmem":
                p = ole32.CoTaskMemAlloc(cb)
                assert p
                pp_mem[0] = p
                return E_FAIL
            return E_FAIL

        def on_free(_this: int, p_mem: int) -> int:
            freed_addrs.append(p_mem)
            if p_mem:
                ole32.CoTaskMemFree(p_mem)
            return S_OK

        # IHostMalloc has 6 slots: QI(0), AddRef(1), Release(2), Alloc(3), DebugAlloc(4), Free(5)
        fixture = _FullVtableComObject(
            str(IHostMallocUnsafe.IID),
            _IHOST_MALLOC_PROTOS,
            {3: on_alloc, 5: on_free},
        )
        raw_val = fixture.adopt_as_com_value()
        try:
            with IHostMallocUnsafe.from_value(raw_val) as hm:
                # 1. ownership="co_task_mem" -> UnsafeOwnedPointer + deterministic `with` release
                with hm.alloc(16, 0, ownership="co_task_mem") as owned:
                    assert isinstance(owned, UnsafeOwnedPointer)
                    assert owned.ownership == "co_task_mem"
                    assert not owned.released
                    assert owned.view(8, 1).read_bytes(0, 8) == b"DYNWINRT"
                assert owned.released
                owned.release()  # idempotent
                with pytest.raises(RuntimeError):
                    _ = owned.pointer

                # 2. weakref.finalize fallback when `release()` is not called explicitly
                leaked_holder = hm.alloc(16, 0, ownership="co_task_mem")
                assert not leaked_holder.released
                del leaked_holder
                gc.collect()

                # 3. ownership="raw" -> DynComRawPointer + pure pointee input on `free(ptr)`
                raw_ptr = hm.alloc(16, 0, ownership="raw")
                assert isinstance(raw_ptr, DynComRawPointer)
                assert not raw_ptr.is_null
                raw_addr = raw_ptr.address
                hm.free(raw_ptr)
                assert freed_addrs == [raw_addr]

                # 4. Caller-supplied slot + nullable=False vs nullable=True
                mode[0] = "ok_null"
                with DynComRawMemory.allocate(PTR_SIZE, PTR_SIZE) as custom_slot:
                    with pytest.raises(RuntimeError, match="null"):
                        hm.alloc(16, 0, ownership="raw", nullable=False, slot=custom_slot)
                    assert not custom_slot.is_released
                    assert (
                        hm.alloc(16, 0, ownership="raw", nullable=True, slot=custom_slot)
                        is None
                    )
                    assert not custom_slot.is_released

                # 5. Failure dirty output with ownership="raw" -> DynComUnsafeError(OSError)
                mode[0] = "fail_dirty_raw"
                with pytest.raises(DynComUnsafeError) as exc_info:
                    hm.alloc(16, 0, ownership="raw")
                err = exc_info.value
                assert isinstance(err, OSError)
                assert err.winerror == E_OUTOFMEMORY
                assert len(err.unsafe_outputs) == 1
                dirty = err.unsafe_outputs[0]
                assert not hasattr(dirty, "pointer")
                assert dirty.parameter == "ppMem"
                assert dirty.mode == "raw"
                assert dirty.address == dirty_block[0]
                assert not dirty.is_null
                assert not dirty.claimed
                taken = dirty.take()
                assert taken.address == dirty_block[0]
                assert dirty.claimed
                # Single-use claim: second `.take()` fails closed!
                with pytest.raises(RuntimeError, match="already been taken"):
                    dirty.take()
                hm.free(taken)
                assert freed_addrs[-1] == dirty_block[0]

                # 6. Failure dirty output with auto-owned `co_task_mem` -> auto-cleaned, plain OSError
                mode[0] = "fail_dirty_cotaskmem"
                with pytest.raises(OSError) as auto_exc:
                    hm.alloc(16, 0, ownership="co_task_mem")
                assert not isinstance(auto_exc.value, DynComUnsafeError)
                assert auto_exc.value.winerror == E_FAIL
        finally:
            raw_val.release()
        assert fixture.refcount == 1

    _run_in_sta(worker)


# ======================================================================
# 3. Pre-dispatch allowedModes enforcement & HandleOutput owned cleanup
#    + ExceptionGroup when failure auto-cleanup also fails
# ======================================================================


def test_allowed_modes_handle_cleanup_and_exception_group(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        DynComUnsafeError,
        DynComUnsafeExceptionGroup,
        ID2D1GdiInteropRenderTargetUnsafe,
        IExtractImageUnsafe,
        IXmlReaderUnsafe,
    )

    def worker() -> None:
        # --- (a) IXmlReader::GetValue (PCWSTR* -> only ["borrowed", "raw"]) ---
        xml_calls = [0]
        sample_wstr = ctypes.create_unicode_buffer("hello-xml")

        def on_get_value(_this: int, ppwsz: Any, pcwch: Any) -> int:
            xml_calls[0] += 1
            ppwsz[0] = ctypes.addressof(sample_wstr)
            if pcwch:
                pcwch[0] = len("hello-xml")
            return S_OK

        # GetValue slot from support metadata
        get_val_slot = next(
            m["absoluteSlot"]
            for m in IXmlReaderUnsafe.support["methods"]
            if m["name"] == "GetValue"
        )
        xml_fixture = _FullVtableComObject(
            str(IXmlReaderUnsafe.IID),
            _IXML_READER_PROTOS,
            {get_val_slot: on_get_value},
        )
        xml_raw = xml_fixture.adopt_as_com_value()
        try:
            with (
                IXmlReaderUnsafe.from_value(xml_raw) as reader,
                DynComRawMemory.allocate(4, 4) as len_mem,
            ):
                for bad_mode in (
                    "co_task_mem",
                    "bstr",
                    "local_alloc",
                    "global_alloc",
                    "safe_array",
                    "com",
                ):
                    with pytest.raises(TypeError, match="does not allow ownership"):
                        reader.get_value(len_mem, ownership=bad_mode)  # type: ignore[call-overload]
                with pytest.raises(TypeError):
                    reader.get_value(len_mem, ownership="com", iid=IID_IUNKNOWN)  # type: ignore[call-overload]
                assert xml_calls[0] == 0

                ptr = reader.get_value(len_mem, ownership="borrowed")
                assert ptr.address == ctypes.addressof(sample_wstr)
                assert len_mem.read_u32(0) == len("hello-xml")
                assert xml_calls[0] == 1
        finally:
            xml_raw.release()

        # --- (b) ID2D1GdiInteropRenderTarget::GetDC (HDC* -> only ["borrowed", "raw"]) ---
        gdi_calls = [0]

        def on_get_dc(_this: int, _mode: int, phdc: Any) -> int:
            gdi_calls[0] += 1
            phdc[0] = 0x1234
            return S_OK

        gdi_fixture = _FullVtableComObject(
            str(ID2D1GdiInteropRenderTargetUnsafe.IID),
            _ID2D1_GDI_INTEROP_PROTOS,
            {3: on_get_dc},
        )
        gdi_raw = gdi_fixture.adopt_as_com_value()
        try:
            with ID2D1GdiInteropRenderTargetUnsafe.from_value(gdi_raw) as gdi:
                for bad_cleanup in (
                    "DeleteDC",
                    "CloseHandle",
                    "DeleteObject",
                    "DestroyIcon",
                    "RegCloseKey",
                    "DestroyMenu",
                ):
                    with pytest.raises(TypeError, match="does not allow cleanup"):
                        gdi.get_dc(0, cleanup=bad_cleanup)  # type: ignore[call-overload]
                assert gdi_calls[0] == 0
                dc_ptr = gdi.get_dc(0, cleanup="borrowed")
                assert dc_ptr.address == 0x1234
                assert gdi_calls[0] == 1
        finally:
            gdi_raw.release()

        # --- (c) IExtractImage::Extract (HBITMAP* -> DeleteObject owned handle + ExceptionGroup) ---
        ext_calls = [0]
        ext_mode = ["ok_bitmap"]

        def on_extract(_this: int, phbmp: Any) -> int:
            ext_calls[0] += 1
            if ext_mode[0] == "ok_bitmap":
                hbmp = gdi32.CreateBitmap(4, 4, 1, 32, None)
                assert hbmp
                phbmp[0] = hbmp
                return S_OK
            # Dirty bogus handle + HRESULT failure -> DeleteObject fails -> DynComUnsafeExceptionGroup!
            phbmp[0] = 0xDEADBEEF
            return E_FAIL

        ext_fixture = _FullVtableComObject(
            str(IExtractImageUnsafe.IID),
            _IEXTRACT_IMAGE_PROTOS,
            {4: on_extract},
        )
        ext_raw = ext_fixture.adopt_as_com_value()
        try:
            with IExtractImageUnsafe.from_value(ext_raw) as ext:
                with pytest.raises(TypeError, match="does not allow cleanup"):
                    ext.extract(cleanup="CloseHandle")  # type: ignore[call-overload]
                assert ext_calls[0] == 0

                bmp_buf = (ctypes.c_byte * 64)()
                with ext.extract(cleanup="DeleteObject") as owned_bmp:
                    assert isinstance(owned_bmp, DynComOwnedHandle)
                    assert owned_bmp.cleanup_kind == "DeleteObject"
                    raw_hbmp = owned_bmp.value
                    assert gdi32.GetObjectW(raw_hbmp, 64, bmp_buf) > 0
                assert owned_bmp.is_released
                assert gdi32.GetObjectW(raw_hbmp, 64, bmp_buf) == 0
                assert gdi32.DeleteObject(raw_hbmp) == 0

                # Native call fails AND dirty handle cleanup fails -> DynComUnsafeExceptionGroup
                # preserving take-once UnsafeFailureOutput for retry!
                ext_mode[0] = "fail_bogus_handle"
                with pytest.raises(DynComUnsafeExceptionGroup) as eg_info:
                    ext.extract(cleanup="DeleteObject")
                eg = eg_info.value
                assert isinstance(eg, ExceptionGroup)
                assert len(eg.exceptions) == 2
                assert isinstance(eg.exceptions[0], DynComUnsafeError)
                assert eg.exceptions[0].winerror == E_FAIL
                assert len(eg.unsafe_outputs) == 1
                assert eg.exceptions[0].unsafe_outputs == eg.unsafe_outputs
                rec = eg.unsafe_outputs[0]
                assert not hasattr(rec, "pointer")
                assert rec.parameter == "phBmpThumbnail"
                assert rec.mode == "DeleteObject"
                assert rec.address == 0xDEADBEEF
                assert not rec.is_null
                assert not rec.claimed
                recovered_ptr = rec.take()
                assert recovered_ptr.address == 0xDEADBEEF
                assert rec.claimed
                with pytest.raises(RuntimeError, match="already been taken"):
                    rec.take()
        finally:
            ext_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 4. `ownership="com"` with `as_type=` projection & refcount conservation
# ======================================================================


def test_dxgi_object_as_type_projection_and_refcounts(
    generated_unsafe_pkg: Path,
) -> None:
    from com import IMalloc
    from com.unsafe import IDXGIObjectUnsafe

    def worker() -> None:
        # Truthful refcount-tracking IMalloc COM object backed by real CoTaskMemAlloc/Free
        # so we can verify exact +1 callee ownership transfer & refcount conservation!
        alloc_sizes: dict[int, int] = {}

        def malloc_alloc(_this: int, cb: int) -> int:
            ptr = ole32.CoTaskMemAlloc(cb)
            if ptr:
                alloc_sizes[ptr] = cb
            return ptr or 0

        def malloc_free(_this: int, pv: int) -> None:
            if pv:
                alloc_sizes.pop(pv, None)
                ole32.CoTaskMemFree(pv)

        def malloc_get_size(_this: int, pv: int) -> int:
            return alloc_sizes.get(pv, 0)

        def malloc_did_alloc(_this: int, pv: int) -> int:
            return 1 if pv in alloc_sizes else 0

        parent_malloc = _FullVtableComObject(
            str(IMalloc.IID),
            _IMALLOC_PROTOS,
            {
                3: malloc_alloc,
                5: malloc_free,
                6: malloc_get_size,
                7: malloc_did_alloc,
            },
        )
        bogus_obj = _FullVtableComObject(str(uuid.uuid4()), (), {})

        dxgi_calls = [0]
        behavior = ["ok_parent"]

        def on_get_parent(_this: int, _riid: Any, pp_parent: Any) -> int:
            dxgi_calls[0] += 1
            if behavior[0] == "bad_iid":
                bogus_obj.refcount += 1
                pp_parent[0] = bogus_obj.address
                return S_OK
            if behavior[0] == "fail_dirty":
                parent_malloc.refcount += 1
                pp_parent[0] = parent_malloc.address
                return E_FAIL
            # Genuine COM +1 AddRef transferred into the output slot!
            parent_malloc.refcount += 1
            pp_parent[0] = parent_malloc.address
            return S_OK

        # IDXGIObject has 7 slots (QI, AddRef, Release, SetPrivateData, SetPrivateDataInterface, GetPrivateData, GetParent)
        dxgi_fixture = _FullVtableComObject(
            str(IDXGIObjectUnsafe.IID),
            _IDXGI_OBJECT_PROTOS,
            {6: on_get_parent},
        )
        dxgi_raw = dxgi_fixture.adopt_as_com_value()
        try:
            with (
                IDXGIObjectUnsafe.from_value(dxgi_raw) as dxgi,
                DynComRawMemory.allocate(16, 4) as iid_mem,
            ):
                assert parent_malloc.refcount == 1
                # Non-registered as_type fails closed BEFORE dispatch!
                with pytest.raises(TypeError):
                    dxgi.get_parent(iid_mem, ownership="com", as_type=object)  # type: ignore[arg-type]
                assert dxgi_calls[0] == 0
                assert parent_malloc.refcount == 1

                # Valid as_type=IMalloc projects directly to safe IMalloc with exact +1 refcount!
                with dxgi.get_parent(iid_mem, ownership="com", as_type=IMalloc) as parent:
                    assert isinstance(parent, IMalloc)
                    assert parent_malloc.refcount == 2
                    alloc = parent.alloc(32)
                    assert alloc is not None
                    assert parent.get_size(alloc) == 32
                    parent.free(alloc)
                assert parent_malloc.refcount == 1
                assert _iunknown_refcount(parent_malloc.address) == 1

                # Valid iid= returns DynComValue with exact refcount conservation!
                with dxgi.get_parent(iid_mem, ownership="com", iid=IMalloc.IID) as raw_parent:
                    assert isinstance(raw_parent, DynComValue)
                    assert not raw_parent.is_null()
                    assert parent_malloc.refcount == 2
                assert parent_malloc.refcount == 1

                # Returning an object failing QI releases the callee's +1 (zero leak!)
                behavior[0] = "bad_iid"
                assert bogus_obj.refcount == 1
                with pytest.raises(OSError) as qi_exc:
                    dxgi.get_parent(iid_mem, ownership="com", as_type=IMalloc)
                assert qi_exc.value.winerror == E_NOINTERFACE
                assert bogus_obj.refcount == 1

                # Failure HRESULT with dirty COM pointer written -> auto-released (zero leak!)
                behavior[0] = "fail_dirty"
                with pytest.raises(OSError) as fail_exc:
                    dxgi.get_parent(iid_mem, ownership="com", as_type=IMalloc)
                assert fail_exc.value.winerror == E_FAIL
                assert parent_malloc.refcount == 1
        finally:
            dxgi_raw.release()
        assert dxgi_fixture.refcount == 1
        assert parent_malloc.refcount == 1
        assert not alloc_sizes

    _run_in_sta(worker)


# ======================================================================
# 5. Multi-output NamedTuple & sibling extraction rollback (IDWriteFontFace)
# ======================================================================


def test_font_face_multi_output_namedtuple_and_span_overlap(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        DynComUnsafeError,
        DynComUnsafeExceptionGroup,
        IDWriteFontFaceUnsafe,
        PointerOutput,
        UnsafeOwnedPointer,
    )

    def worker() -> None:
        ff_calls = [0]
        null_second = [False]
        table_bytes = (ctypes.c_ubyte * 16)(*range(16))

        def on_try_get_font_table(
            _this: int,
            _tag: int,
            pp_data: Any,
            p_size: Any,
            pp_ctx: Any,
            p_exists: Any,
        ) -> int:
            ff_calls[0] += 1
            pp_data[0] = ctypes.addressof(table_bytes)
            p_size[0] = 16
            p_exists[0] = 1
            if null_second[0]:
                pp_ctx[0] = 0
            else:
                ctx_mem = ole32.CoTaskMemAlloc(8)
                assert ctx_mem
                pp_ctx[0] = ctx_mem
            return S_OK

        slot = next(
            m["absoluteSlot"]
            for m in IDWriteFontFaceUnsafe.support["methods"]
            if m["name"] == "TryGetFontTable"
        )
        ff_fixture = _FullVtableComObject(
            str(IDWriteFontFaceUnsafe.IID),
            _IDWRITE_FONT_FACE_PROTOS,
            {slot: on_try_get_font_table},
        )
        ff_raw = ff_fixture.adopt_as_com_value()
        try:
            with (
                IDWriteFontFaceUnsafe.from_value(ff_raw) as ff,
                DynComRawMemory.allocate(16, 4) as shared_buf,
            ):
                size_mem = shared_buf.slice(0, 4, 4)
                exists_mem = shared_buf.slice(4, 4, 4)

                # Overlapping writable spans rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="overlap"):
                    ff.try_get_font_table(
                        0x68656164,
                        size_mem,
                        size_mem,
                        table_data=PointerOutput.borrowed(),
                        table_context=PointerOutput.co_task_mem(),
                    )
                assert ff_calls[0] == 0

                # Happy path: NamedTuple supports both attribute access & unpacking!
                res = ff.try_get_font_table(
                    0x68656164,
                    size_mem,
                    exists_mem,
                    table_data=PointerOutput.borrowed(),
                    table_context=PointerOutput.co_task_mem(),
                )
                assert res.table_data.address == ctypes.addressof(table_bytes)
                assert isinstance(res.table_context, UnsafeOwnedPointer)
                td, tc = res
                assert td.address == ctypes.addressof(table_bytes)
                assert size_mem.read_u32(0) == 16
                assert exists_mem.read_i32(0) == 1
                tc.release()

                # Sibling extraction failure: table_data ("raw") already extracted when
                # table_context (nullable=False) is null -> attached to DynComUnsafeError!
                null_second[0] = True
                with pytest.raises(DynComUnsafeError) as exc_info:
                    ff.try_get_font_table(
                        0x68656164,
                        size_mem,
                        exists_mem,
                        table_data=PointerOutput.raw(),
                        table_context=PointerOutput.co_task_mem(nullable=False),
                    )
                assert len(exc_info.value.unsafe_outputs) == 1
                assert exc_info.value.unsafe_outputs[0].parameter == "tableData"
                assert (
                    exc_info.value.unsafe_outputs[0].take().address
                    == ctypes.addressof(table_bytes)
                )

                # Multi-output post-extraction rollback where releasing already-extracted
                # output #1 (`local_alloc` on non-LocalAlloc address) ALSO fails ->
                # DynComUnsafeExceptionGroup preserves take-once UnsafeFailureOutput for output #1!
                with pytest.raises(DynComUnsafeExceptionGroup) as eg_info:
                    ff.try_get_font_table(
                        0x68656164,
                        size_mem,
                        exists_mem,
                        table_data=PointerOutput.local_alloc(),
                        table_context=PointerOutput.co_task_mem(nullable=False),
                    )
                eg = eg_info.value
                assert isinstance(eg, ExceptionGroup)
                assert len(eg.exceptions) == 2
                assert isinstance(eg.exceptions[0], DynComUnsafeError)
                assert len(eg.unsafe_outputs) == 1
                assert eg.exceptions[0].unsafe_outputs == eg.unsafe_outputs
                rec = eg.unsafe_outputs[0]
                assert not hasattr(rec, "pointer")
                assert rec.parameter == "tableData"
                assert rec.mode == "local_alloc"
                assert rec.address == ctypes.addressof(table_bytes)
                assert not rec.is_null
                assert not rec.claimed
                assert rec.take().address == ctypes.addressof(table_bytes)
                assert rec.claimed
                with pytest.raises(RuntimeError, match="already been taken"):
                    rec.take()
                gc.collect()
        finally:
            ff_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 6. DirectReturn pointer & handle (`ID3DBlobUnsafe`, `ID2D1HwndRenderTargetUnsafe`)
# ======================================================================


def test_direct_return_pointer_and_handle(generated_unsafe_pkg: Path) -> None:
    from com.unsafe import ID2D1HwndRenderTargetUnsafe, ID3DBlobUnsafe

    def worker() -> None:
        # (a) ID3DBlob: GetBufferPointer (slot 3) -> void*, GetBufferSize (slot 4) -> usize
        payload = (ctypes.c_ubyte * 12)(*b"HELLO_D3DBLB")
        blob_calls = [0]

        def on_get_ptr(_this: int) -> int:
            blob_calls[0] += 1
            return ctypes.addressof(payload)

        def on_get_size(_this: int) -> int:
            return 12

        blob_fixture = _FullVtableComObject(
            str(ID3DBlobUnsafe.IID),
            _ID3D_BLOB_PROTOS,
            {3: on_get_ptr, 4: on_get_size},
        )
        blob_raw = blob_fixture.adopt_as_com_value()
        try:
            with ID3DBlobUnsafe.from_value(blob_raw) as blob:
                with pytest.raises(TypeError, match="does not allow ownership"):
                    blob.get_buffer_pointer(ownership="co_task_mem")  # type: ignore[call-overload]
                with pytest.raises(TypeError):
                    blob.get_buffer_pointer(ownership="borrowed", slot=None)  # type: ignore[call-overload]
                assert blob_calls[0] == 0

                ptr = blob.get_buffer_pointer(ownership="borrowed")
                assert ptr.address == ctypes.addressof(payload)
                assert blob.get_buffer_size() == 12
                with DynComRawMemory.from_unsafe_pointer(ptr, 12, 1) as view:
                    assert view.read_bytes(0, 12) == b"HELLO_D3DBLB"
        finally:
            blob_raw.release()

        # (b) ID2D1HwndRenderTarget: GetHwnd -> HWND
        hwnd_calls = [0]

        def on_get_hwnd(_this: int) -> int:
            hwnd_calls[0] += 1
            return 0x000A0B0C

        hwnd_slot = next(
            m["absoluteSlot"]
            for m in ID2D1HwndRenderTargetUnsafe.support["methods"]
            if m["name"] == "GetHwnd"
        )
        hwnd_fixture = _FullVtableComObject(
            str(ID2D1HwndRenderTargetUnsafe.IID),
            _ID2D1_HWND_RENDER_TARGET_PROTOS,
            {hwnd_slot: on_get_hwnd},
        )
        hwnd_raw = hwnd_fixture.adopt_as_com_value()
        try:
            with ID2D1HwndRenderTargetUnsafe.from_value(hwnd_raw) as rt:
                with pytest.raises(TypeError, match="does not allow cleanup"):
                    rt.get_hwnd(cleanup="CloseHandle")  # type: ignore[call-overload]
                assert hwnd_calls[0] == 0

                h = rt.get_hwnd(cleanup="borrowed")
                assert h.address == 0x000A0B0C
                assert hwnd_calls[0] == 1
        finally:
            hwnd_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 7. InterfaceReplacement: pre-dispatch in-place rollback (`_rollback_transfer`),
#    post-entry replacement, unchanged violation, & owner non-aliasing
# ======================================================================


def test_interface_replacement_rollback_and_post_entry(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import (
        ISdoMachine2Unsafe,
        IWICBitmapEncoderUnsafe,
        InterfaceReplacement,
    )

    def worker() -> None:
        # IWICBitmapEncoder::CreateNewFrame(ppIFrameEncode, ppIEncoderOptions) at slot 10
        # Default metadata IID for ppIEncoderOptions is IPropertyBag2:
        # 22F55882-280B-11D0-A8A9-00A0C90C2004
        IID_IPROPERTY_BAG2 = "22F55882-280B-11D0-A8A9-00A0C90C2004"

        prop_old = _FullVtableComObject(IID_IPROPERTY_BAG2, _IPROPERTY_BAG2_PROTOS, {})
        prop_new = _FullVtableComObject(IID_IPROPERTY_BAG2, _IPROPERTY_BAG2_PROTOS, {})

        enc_calls = [0]
        enc_behavior = ["replace_consumes"]

        def on_create_new_frame(
            _this: int,
            _pp_frame: Any,
            pp_opts: Any,
        ) -> int:
            enc_calls[0] += 1
            old_addr = pp_opts[0]
            if enc_behavior[0] == "replace_consumes":
                # Callee consumes old +1 (Release) and writes new +1 (AddRef)
                assert old_addr == prop_old.address
                prop_old.refcount -= 1
                prop_new.refcount += 1
                pp_opts[0] = prop_new.address
                return S_OK
            if enc_behavior[0] == "replace_preserves":
                # Callee does NOT release old; writes new +1
                assert old_addr == prop_old.address
                prop_new.refcount += 1
                pp_opts[0] = prop_new.address
                return S_OK
            if enc_behavior[0] == "keep_unchanged":
                return S_OK
            if enc_behavior[0] == "violate_unchanged":
                prop_new.refcount += 1
                pp_opts[0] = prop_new.address
                return S_OK
            return E_FAIL

        create_slot = next(
            m["absoluteSlot"]
            for m in IWICBitmapEncoderUnsafe.support["methods"]
            if m["name"] == "CreateNewFrame"
        )
        enc_fixture = _FullVtableComObject(
            str(IWICBitmapEncoderUnsafe.IID),
            _IWIC_BITMAP_ENCODER_PROTOS,
            {create_slot: on_create_new_frame},
        )
        enc_raw = enc_fixture.adopt_as_com_value()
        try:
            with (
                IWICBitmapEncoderUnsafe.from_value(enc_raw) as enc,
                DynComRawMemory.allocate(PTR_SIZE, PTR_SIZE) as frame_slot,
            ):
                # (a) Pre-dispatch in-place rollback of `consumes_old`!
                # Release `enc` BEFORE calling so `activate_records` performs Phase 2
                # `_transfer_for_dispatch` and then `_invoke_all_tracked` fails pre-dispatch
                # (`not _dispatch_entered`), rolling back `owner` IN PLACE!
                enc_temp = IWICBitmapEncoderUnsafe.from_value(enc_raw)
                enc_temp.release()
                owner_rollback = prop_old.adopt_as_owned_pointer()
                rc_before = prop_old.refcount
                with pytest.raises(RuntimeError):
                    enc_temp.create_new_frame(
                        frame_slot,
                        InterfaceReplacement(owner_rollback, mode="consumes_old"),
                    )
                assert enc_calls[0] == 0
                assert not owner_rollback.is_released, "consumes_old owner must be restored in-place!"
                assert owner_rollback.address == prop_old.address
                assert prop_old.refcount == rc_before

                # (b) Post-entry `consumes_old` replacement (using the restored owner!)
                enc_behavior[0] = "replace_consumes"
                with enc.create_new_frame(
                    frame_slot,
                    InterfaceReplacement(owner_rollback, mode="consumes_old"),
                ) as rep:
                    assert owner_rollback.is_released
                    assert rep.previous is None
                    assert rep.current is not None
                    assert rep.current.address == prop_new.address
                assert prop_old.refcount == 1
                assert prop_new.refcount == 1

                # (c) Post-entry `preserves_old` replacement
                enc_behavior[0] = "replace_preserves"
                owner_pres = prop_old.adopt_as_owned_pointer()
                with enc.create_new_frame(
                    frame_slot,
                    InterfaceReplacement(owner_pres, mode="preserves_old"),
                ) as rep2:
                    assert rep2.previous is owner_pres
                    assert rep2.current is not None
                    assert rep2.current.address == prop_new.address
                assert prop_old.refcount == 1
                assert prop_new.refcount == 1

                # (d) `unchanged` contract: succeeds when unchanged, cleans up on violation!
                owner_unch = prop_old.adopt_as_owned_pointer()
                enc_behavior[0] = "keep_unchanged"
                rep3 = enc.create_new_frame(
                    frame_slot,
                    InterfaceReplacement(owner_unch, mode="unchanged"),
                )
                assert rep3.previous is owner_unch
                assert rep3.current is owner_unch

                enc_behavior[0] = "violate_unchanged"
                with pytest.raises(RuntimeError, match="unchanged"):
                    enc.create_new_frame(
                        frame_slot,
                        InterfaceReplacement(owner_unch, mode="unchanged"),
                    )
                # Dirty replacement pointer was automatically released; original owner still live!
                assert prop_new.refcount == 1
                assert not owner_unch.is_released
                owner_unch.release()
                assert prop_old.refcount == 1
        finally:
            enc_raw.release()

        # (e) Owner non-aliasing across dual replacement (ISdoMachine2::SyncConfigAgainstTemplates)
        sdo_calls = [0]
        sync_slot = next(
            m["absoluteSlot"]
            for m in ISdoMachine2Unsafe.support["methods"]
            if m["name"] == "SyncConfigAgainstTemplates"
        )

        def on_sync(
            _this: int,
            _bstr: int,
            _pp_cfg: Any,
            _pp_tpl: Any,
            _forced: int,
        ) -> int:
            sdo_calls[0] += 1
            return S_OK

        sdo_fixture = _FullVtableComObject(
            str(ISdoMachine2Unsafe.IID),
            _ISDO_MACHINE2_PROTOS,
            {sync_slot: on_sync},
        )
        sdo_raw = sdo_fixture.adopt_as_com_value()
        try:
            with (
                ISdoMachine2Unsafe.from_value(sdo_raw) as sdo,
                prop_old.adopt_as_owned_pointer() as shared_owner,
                prop_new.adopt_as_owned_pointer() as second_owner,
            ):
                # Passing the SAME owner to both replacement slots fails closed BEFORE dispatch!
                with pytest.raises(ValueError, match="multiple InterfaceReplacement"):
                    sdo.sync_config_against_templates(
                        "svc",
                        InterfaceReplacement(shared_owner, mode="unchanged"),
                        InterfaceReplacement(shared_owner, mode="unchanged"),
                        0,
                    )
                assert sdo_calls[0] == 0

                # Distinct owners succeed and return a NamedTuple!
                sdo_res = sdo.sync_config_against_templates(
                    "svc",
                    InterfaceReplacement(shared_owner, mode="unchanged"),
                    InterfaceReplacement(second_owner, mode="unchanged"),
                    0,
                )
                assert sdo_calls[0] == 1
                assert sdo_res.config_root.current is shared_owner
                assert sdo_res.templates_root.current is second_owner
        finally:
            sdo_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 8. CountedBuffer fixed-length (CountConst = 128) & bounded memory checks
# ======================================================================


def test_still_image_counted_buffer_fixed_length_and_bounded_memory(
    generated_unsafe_pkg: Path,
) -> None:
    from com.unsafe import IStillImageWUnsafe

    def worker() -> None:
        sti_calls = [0]

        def on_launch(
            _this: int,
            p_dev: int,
            p_evt_code: Any,
            p_evt_name: int,
        ) -> int:
            sti_calls[0] += 1
            dev_utf16 = "Scanner0\0".encode("utf-16-le")
            evt_utf16 = "ScanBtn\0".encode("utf-16-le")
            ctypes.memmove(p_dev, dev_utf16, len(dev_utf16))
            ctypes.memmove(p_evt_name, evt_utf16, len(evt_utf16))
            if p_evt_code:
                p_evt_code[0] = 42
            return S_OK

        launch_slot = next(
            m["absoluteSlot"]
            for m in IStillImageWUnsafe.support["methods"]
            if m["name"] == "GetSTILaunchInformation"
        )
        sti_fixture = _FullVtableComObject(
            str(IStillImageWUnsafe.IID),
            _ISTILL_IMAGE_W_PROTOS,
            {launch_slot: on_launch},
        )
        sti_raw = sti_fixture.adopt_as_com_value()
        try:
            with (
                IStillImageWUnsafe.from_value(sti_raw) as sti,
                DynComRawMemory.allocate(256, 2) as dev_ok,
                DynComRawMemory.allocate(256, 2) as evt_ok,
                DynComRawMemory.allocate(254, 2) as too_small,
                DynComRawMemory.allocate(256, 1) as misaligned,
                DynComRawMemory.allocate(4, 4) as code_mem,
            ):
                # 1. Raw DynComRawPointer rejected BEFORE dispatch!
                with pytest.raises(TypeError, match="DynComRawMemory"):
                    sti.get_sti_launch_information(dev_ok.pointer(), code_mem, evt_ok)  # type: ignore[arg-type]
                # 2. Undersized buffer (< 128 * 2 = 256 bytes) rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="256 bytes"):
                    sti.get_sti_launch_information(too_small, code_mem, evt_ok)
                # 3. Misaligned buffer (alignment 1 < 2) rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="alignment"):
                    sti.get_sti_launch_information(misaligned, code_mem, evt_ok)
                # 4. Overlapping writable buffers rejected BEFORE dispatch!
                with pytest.raises(ValueError, match="overlap"):
                    sti.get_sti_launch_information(dev_ok, code_mem, dev_ok)
                assert sti_calls[0] == 0

                # 5. Valid 256-byte align-2 buffers + optional pdwEventCode succeed!
                sti.get_sti_launch_information(dev_ok, code_mem, evt_ok)
                assert sti_calls[0] == 1
                assert code_mem.read_u32(0) == 42
                assert dev_ok.read_bytes(0, 18).decode("utf-16-le") == "Scanner0\0"
                assert evt_ok.read_bytes(0, 16).decode("utf-16-le") == "ScanBtn\0"

                # Optional pdwEventCode=None passes native NULL!
                sti.get_sti_launch_information(dev_ok, None, evt_ok)
                assert sti_calls[0] == 2
        finally:
            sti_raw.release()

    _run_in_sta(worker)


# ======================================================================
# 9. PEP 517 `--emit-wheel` install, import, and importlib.resources
# ======================================================================


def test_emitted_wheel_installs_imports_and_exposes_support_json(
    generated_unsafe_pkg: Path,
    tmp_path: Path,
) -> None:
    wheels = list((generated_unsafe_pkg / "dist").glob("*.whl"))
    assert len(wheels) == 1, wheels
    wheel_path = wheels[0]

    # Verify wheel RECORD contains support.json and unsafe modules.
    with zipfile.ZipFile(wheel_path) as zf:
        names = set(zf.namelist())
        pkg_name = generated_unsafe_pkg.name.replace("-", "_")
        assert f"{pkg_name}/com/unsafe/support.json" in names
        assert f"{pkg_name}/com/unsafe/_runtime.py" in names
        assert f"{pkg_name}/com/unsafe/__init__.py" in names
        rec_name = next(n for n in names if n.endswith(".dist-info/RECORD"))
        record_text = zf.read(rec_name).decode("utf-8")
        assert f"{pkg_name}/com/unsafe/support.json" in record_text

    # Unpack wheel into an isolated site directory (simulating `pip install`) and
    # verify live import + importlib.resources.files(...) in a clean subprocess!
    site_dir = tmp_path / "site"
    with zipfile.ZipFile(wheel_path) as zf:
        zf.extractall(site_dir)

    support_doc = json.loads(
        (generated_unsafe_pkg / "com" / "unsafe" / "support.json").read_text(encoding="utf-8")
    )
    expected_schema = support_doc["schemaVersion"]
    assert expected_schema == 14

    probe = f"""
import importlib.resources
import json
import sys

sys.path.insert(0, {str(site_dir)!r})
import {pkg_name}
import {pkg_name}.com as safe_com
import {pkg_name}.com.unsafe as unsafe_com

assert "IMalloc" in safe_com.__all__
assert "unsafe" not in safe_com.__all__
assert not any("Unsafe" in n for n in safe_com.__all__)

assert unsafe_com.ID3DBlobUnsafe.support["schemaVersion"] == {expected_schema!r}
res_text = (
    importlib.resources.files("{pkg_name}.com.unsafe")
    .joinpath("support.json")
    .read_text(encoding="utf-8")
)
doc = json.loads(res_text)
assert doc["schemaVersion"] == {expected_schema!r}
assert any(
    i["interfaceName"] == "Windows.Win32.Graphics.Direct3D.ID3DBlob"
    for i in doc["interfaces"]
)
print("wheel-import-ok")
"""
    res = subprocess.run(
        [sys.executable, "-c", probe],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, f"wheel probe failed:\n{res.stdout}\n{res.stderr}"
    assert "wheel-import-ok" in res.stdout


# ======================================================================
# 10. Optional strict mypy / pyright check (honors DYNWINRT_REQUIRE_PYRIGHT)
# ======================================================================


def test_generated_unsafe_optional_typecheck(
    generated_unsafe_pkg: Path,
    tmp_path: Path,
) -> None:
    require_pyright = os.environ.get("DYNWINRT_REQUIRE_PYRIGHT") == "1"
    pyright = os.environ.get("DYNWINRT_PYRIGHT") or shutil.which("pyright")
    if pyright is None:
        if require_pyright:
            pytest.fail("DYNWINRT_REQUIRE_PYRIGHT=1 but pyright was not found")
        pytest.skip("pyright not available in this environment")

    stubs_dir = tmp_path / "stubs"
    shutil.copytree(REPO_ROOT / "bindings" / "py" / "python" / "dynwinrt", stubs_dir / "dynwinrt")
    shutil.copy(REPO_ROOT / "bindings" / "py" / "dynwinrt.pyi", stubs_dir / "dynwinrt" / "__init__.pyi")
    cfg = tmp_path / "pyrightconfig.json"
    cfg.write_text(
        json.dumps(
            {
                "extraPaths": [str(generated_unsafe_pkg), str(stubs_dir)],
                "typeCheckingMode": "strict",
            }
        ),
        encoding="utf-8",
    )
    res = subprocess.run(
        [pyright, "-p", str(cfg), str(generated_unsafe_pkg / "com")],
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, f"pyright strict failed:\n{res.stdout}\n{res.stderr}"
