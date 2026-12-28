// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { watchDiagnostics } from '../runtime_diagnostics.cjs';
import { randomUUID } from 'node:crypto';
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import {
  DynComFormatEtc,
  DynComStgMedium,
  enterComApartment,
  projectAs,
} from '../../../../bindings/js/dist/com.js';
import { DynCom } from '../../../../bindings/js/dist/com-abi.js';
import { IDataObject } from '../../e2e_generated/com/infrastructure/com/index.mjs';
import { IStream } from '../../e2e_generated/com/stream/com/index.mjs';
import { IWICImagingFactory, IWICStream } from '../../e2e_generated/com/wic/com/index.mjs';

const CLSID_STD_OLE_LINK = '00000300-0000-0000-c000-000000000046';
const CLSID_WIC_IMAGING_FACTORY = 'cacaf262-9370-4615-a13b-9f5539da4c0a';
const OLE_E_NOTRUNNING = 0x80040005;
const GENERIC_READ = 0x80000000;

function projectOwned(value, type) {
  try {
    return projectAs(value, type);
  } finally {
    value.release();
  }
}

// An unbound OLE link rejects both calls without contacting a source or the clipboard.
function checkDisconnected(data, format, medium) {
  const notRunning = error => (error.hresult >>> 0) === OLE_E_NOTRUNNING;
  assert.throws(() => data.setData(format, medium), notRunning);
  assert.throws(() => data.getData(format), notRunning);
}

using diagnostics = watchDiagnostics('com');
using apartment = enterComApartment(0);
using data = projectOwned(DynCom.coCreateInstance(CLSID_STD_OLE_LINK, IDataObject.IID), IDataObject);
using factory = projectOwned(
  DynCom.coCreateInstance(CLSID_WIC_IMAGING_FACTORY, IWICImagingFactory.IID),
  IWICImagingFactory,
);
const path = fileURLToPath(new URL(`../../e2e_generated/medium-${randomUUID()}-東京.bin`, import.meta.url));
const payload = Buffer.from('dynwinrt WIC stream');
writeFileSync(path, payload, { flag: 'wx' });
try {
  let streamMedium;
  const rawSource = factory.createStream();
  try {
    using source = projectAs(rawSource, IWICStream);
    source.initializeFromFilename(path, GENERIC_READ);
    streamMedium = DynComStgMedium.fromStream(rawSource);
  } finally {
    rawSource.release();
  }
  {
    let raw;
    {
      using medium = streamMedium;
      assert.equal(medium.tymed, 4);
      checkDisconnected(data, DynComFormatEtc.stream(0x204), medium);
      raw = medium.toStream();
    }
    using stream = projectOwned(raw, IStream);
    assert.deepEqual(stream.read(Buffer.alloc(payload.length)), [0, payload]);
  }
  {
    using medium = DynComStgMedium.fromOwnedFile(path);
    assert.equal(medium.tymed, 2);
    checkDisconnected(data, DynComFormatEtc.file(0x202), medium);
    assert.equal(medium.filePath(), path);
    assert.deepEqual(readFileSync(path), payload);
  }
  assert.equal(existsSync(path), false);
} finally {
  rmSync(path, { force: true });
}

console.log('data-object ok');
