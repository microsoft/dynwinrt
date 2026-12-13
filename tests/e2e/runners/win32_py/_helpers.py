# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Shared helpers for stock-Windows Python Flat Win32 E2E runners."""

from __future__ import annotations

import argparse
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
import shutil
import sys
import tempfile
import time


def setup_generated_imports() -> Path:
    parser = argparse.ArgumentParser()
    parser.add_argument("--generated", required=True, help="Generated Win32 Python output root")
    args = parser.parse_args()
    generated_root = Path(args.generated).resolve()
    root_str = str(generated_root)
    if root_str not in sys.path:
        sys.path.insert(0, root_str)
    return generated_root


@contextmanager
def temp_directory(prefix: str = "dynwinrt_win32_py_") -> Iterator[Path]:
    """Temporary directory with brief Windows WinError 32 retry on teardown."""
    path = Path(tempfile.mkdtemp(prefix=prefix))
    try:
        yield path
    finally:
        for attempt in range(10):
            try:
                shutil.rmtree(path)
                break
            except PermissionError:
                if attempt == 9:
                    shutil.rmtree(path, ignore_errors=True)
                else:
                    time.sleep(0.1)
