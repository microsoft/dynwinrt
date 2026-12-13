# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Shared zero-overhead static ``NewType`` brands for Win32 handle types.

Re-exported by both ``dynwinrt.com`` and ``dynwinrt.win32`` so branded handles
interoperate seamlessly across Classic COM and Flat Win32 namespaces under
strict static type checkers (``mypy --strict``, ``pyright``).
"""

from __future__ import annotations

from typing import NewType

HANDLE = NewType("HANDLE", int)
HWND = NewType("HWND", int)
HACCEL = NewType("HACCEL", int)
HBITMAP = NewType("HBITMAP", int)
HBRUSH = NewType("HBRUSH", int)
HCURSOR = NewType("HCURSOR", int)
HDC = NewType("HDC", int)
HDESK = NewType("HDESK", int)
HDWP = NewType("HDWP", int)
HENHMETAFILE = NewType("HENHMETAFILE", int)
HFILE = NewType("HFILE", int)
HFONT = NewType("HFONT", int)
HGDIOBJ = NewType("HGDIOBJ", int)
HGLOBAL = NewType("HGLOBAL", int)
HHOOK = NewType("HHOOK", int)
HICON = NewType("HICON", int)
HIMAGELIST = NewType("HIMAGELIST", int)
HINSTANCE = NewType("HINSTANCE", int)
HKEY = NewType("HKEY", int)
HKL = NewType("HKL", int)
HLOCAL = NewType("HLOCAL", int)
HMENU = NewType("HMENU", int)
HMETAFILE = NewType("HMETAFILE", int)
HMODULE = NewType("HMODULE", int)
HMONITOR = NewType("HMONITOR", int)
HPALETTE = NewType("HPALETTE", int)
HPEN = NewType("HPEN", int)
HRAWINPUT = NewType("HRAWINPUT", int)
HRGN = NewType("HRGN", int)
HRSRC = NewType("HRSRC", int)
HTHEME = NewType("HTHEME", int)
HWINSTA = NewType("HWINSTA", int)
SC_HANDLE = NewType("SC_HANDLE", int)
SERVICE_STATUS_HANDLE = NewType("SERVICE_STATUS_HANDLE", int)
DPI_AWARENESS_CONTEXT = NewType("DPI_AWARENESS_CONTEXT", int)
SOCKET = NewType("SOCKET", int)
HCERTSTORE = NewType("HCERTSTORE", int)
