# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""PyInstaller hook for ``dynwinrt``."""

from __future__ import annotations

from importlib import import_module as _import_module
from typing import Any


def _collect() -> tuple[list[str], list[tuple[str, str]]]:
    try:
        hooks: Any = _import_module("PyInstaller.utils.hooks")
    except ModuleNotFoundError as exc:
        if exc.name not in ("PyInstaller", "PyInstaller.utils", "PyInstaller.utils.hooks"):
            raise
        return [], []
    hidden: list[str] = list(
        hooks.collect_submodules(
            "dynwinrt",
            filter=lambda name: name != "dynwinrt._pyinstaller"
            and not name.startswith("dynwinrt._pyinstaller."),
        )
    )
    if "dynwinrt._implementation" not in hidden:
        hidden.append("dynwinrt._implementation")
    collected_datas: list[tuple[str, str]] = list(hooks.copy_metadata("dynwinrt"))
    return hidden, collected_datas


hiddenimports, datas = _collect()
