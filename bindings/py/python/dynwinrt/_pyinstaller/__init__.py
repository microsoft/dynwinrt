# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""PyInstaller hook directory discovery for ``dynwinrt``."""

from __future__ import annotations

from pathlib import Path

__all__ = ["get_hook_dirs"]


def get_hook_dirs() -> list[str]:
    """Return directories containing PyInstaller hooks for ``dynwinrt``."""
    return [str(Path(__file__).resolve().parent)]
