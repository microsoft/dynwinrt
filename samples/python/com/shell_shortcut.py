# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

"""Save and reload a temporary shortcut without launching its target."""

import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from dynwinrt.com import COINIT_APARTMENTTHREADED, ComApartment, DynComPropVariant, project_as
from generated.com import IPersistFile, IPropertyStore, PROPERTYKEY, ShellLink

description = "DynWinRT Python shortcut"
app_id = "Microsoft.DynWinRT.Sample"
target = Path(sys.executable).resolve()

with (
    TemporaryDirectory() as directory,
    ComApartment(COINIT_APARTMENTTHREADED),
    PROPERTYKEY(fmtid="9f4c2855-9f79-4b39-a8d0-e1d42de1d5f3", pid=5) as app_id_key,
):
    shortcut = str(Path(directory) / "sample.lnk")
    with ShellLink() as link:
        link.set_path(str(target))
        link.set_description(description)
        with project_as(link, IPropertyStore) as store, DynComPropVariant.from_str(app_id) as value:
            store.set_value(app_id_key, value)
            store.commit()
        with project_as(link, IPersistFile) as file:
            file.save(shortcut, True)

    with ShellLink() as loaded:
        with project_as(loaded, IPersistFile) as file:
            file.load(shortcut, 0)
        path, _ = loaded.get_path(32768, None, 0)
        if Path(path).resolve() != target or loaded.get_description() != description:
            raise RuntimeError("Shortcut path or description did not round-trip")
        with project_as(loaded, IPropertyStore) as store, store.get_value(app_id_key) as value:
            if value.to_str() != app_id:
                raise RuntimeError("Shortcut AppUserModelID did not round-trip")
        print(f"Verified {description}: {path} ({app_id})")
