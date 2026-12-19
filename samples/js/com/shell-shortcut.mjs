// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { mkdtempSync, realpathSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { DynComPropVariant, enterComApartment, projectAs } from '@microsoft/dynwinrt/com';
import { IPersistFile, IPropertyStore, PROPERTYKEY, ShellLink } from './generated/com/index.mjs';

const description = 'DynWinRT JavaScript shortcut';
const appId = 'Microsoft.DynWinRT.Sample';
using apartment = enterComApartment(0);
using appIdKey = new PROPERTYKEY({ fmtid: '9f4c2855-9f79-4b39-a8d0-e1d42de1d5f3', pid: 5 });
const directory = mkdtempSync(join(tmpdir(), 'dynwinrt-'));
try {
  const shortcut = join(directory, 'sample.lnk');
  {
    using link = new ShellLink();
    link.setPath(process.execPath);
    link.setDescription(description);
    using store = projectAs(link, IPropertyStore);
    using value = DynComPropVariant.string(appId);
    store.setValue(appIdKey, value);
    store.commit();
    using file = projectAs(link, IPersistFile);
    file.save(shortcut, true);
  }

  using loaded = new ShellLink();
  using file = projectAs(loaded, IPersistFile);
  file.load(shortcut, 0);
  const [path] = loaded.getPath(32768, null, 0);
  assert.equal(realpathSync.native(path), realpathSync.native(process.execPath));
  assert.equal(loaded.getDescription(), description);
  using store = projectAs(loaded, IPropertyStore);
  using value = store.getValue(appIdKey);
  assert.equal(value.toStringValue(), appId);
  console.log(`Verified ${description}: ${path} (${appId})`);
} finally {
  rmSync(directory, { recursive: true, force: true });
}
