# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

import importlib
import os
from pathlib import Path
import subprocess

import pytest


@pytest.fixture(scope="session")
def storage_sdk(tmp_path_factory):
    root = tmp_path_factory.mktemp("storage")
    codegen = os.environ.get("DYNWINRT_CODEGEN")
    command = [codegen] if codegen else ["cargo", "run", "-q", "-p", "dynwinrt-codegen", "--"]
    subprocess.run(
        [*command, "generate", "--lang", "py", "--no-pyi", "--class-name",
         "Windows.Storage.FileIO,Windows.Storage.PathIO,Windows.Storage.StorageFile,Windows.Storage.Streams.DataWriter,"
         "Windows.Foundation.Uri,Windows.Foundation.PropertyValue,Windows.Foundation.Collections.StringMap,"
         "Windows.Foundation.Collections.PropertySet,Windows.Foundation.Collections.ValueSet",
         "--output", str(root / "storage_sdk")],
        cwd=Path(__file__).resolve().parents[3],
        check=True,
    )
    with pytest.MonkeyPatch.context() as patch:
        patch.syspath_prepend(str(root / "storage_sdk" / "src"))
        yield importlib.import_module("storage_sdk")
