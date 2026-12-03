// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
const require = createRequire(import.meta.url);
const r = require(process.argv[2]);
const g = require(process.argv[3]);
r.roInitialize(1);

const make = kind => {
    const keys = Object.keys(g).filter(k => k.startsWith(`Notice_${kind}_`) && k.endsWith('Create'));
    assert.equal(keys.length, 1);
    return g[keys[0]];
};
const seen = [];
const ch = make('Char16')(c => seen.push(c)), u = make('UInt16')(v => seen.push(v));
// Pinned independently of the generator: c2 and u2 in the same PIID.
ch.cast(r.WinGuid.parse('21270024-8df4-57de-8cb7-cd978f502942')).release();
u.cast(r.WinGuid.parse('30ec2c00-0329-56e8-b227-df210f4d966e')).release();
let calls = 0;
const raw = g.UnitsCreate((c, v) => {
    try { calls++; c(65); v(65535); return 3; }
    finally { g.releaseProjected(c); g.releaseProjected(v); }
});
const invoke = g.UnitsFromValue(raw);
try {
    assert.equal(invoke(ch, u), 3);
    assert.deepEqual(seen, [65, 65535]);
    assert.throws(() => invoke(ch, ch), /80004002|interface/i);
    assert.equal(calls, 1);
    assert.equal(invoke(ch, u), 3);
} finally { g.releaseProjected(invoke); raw.release(); ch.release(); }

const notice = make('String')(() => {});
const notification = g.VoidBatchCreate(([item, empty]) => {
    assert(item instanceof r.DynWinRtValue);
    assert.equal(empty, null);
    item.release();
});
const fire = g.VoidBatchFromValue(notification);
try { fire([notice, null]); } finally { g.releaseProjected(fire); notification.release(); }

let mode = 'ok', exchanges = 0;
const exchange = g.ExchangeNoticesCreate((inputs, capacity) => {
    try {
        exchanges++;
        assert.equal(capacity, 2);
        assert.equal(inputs[1], null);
        inputs[0]('owned element');
        if (mode === 'throw') throw new Error('callback failed');
        return { filled: [notice, null], result: [null, mode === 'bad-output' ? u : notice] };
    } finally { g.releaseProjected(inputs[0]); }
});
const exchangeView = g.ExchangeNoticesFromValue(exchange);
try {
    const capability = Object.getOwnPropertyDescriptor(r.DynWinRtValue.prototype, 'arrayValues');
    try {
        delete r.DynWinRtValue.prototype.arrayValues;
        assert.throws(() => g.ExchangeNoticesCreate(() => ({})), /matching dynwinrt runtime/);
        assert.throws(() => exchangeView([], 0), /matching dynwinrt runtime/);
    } finally { Object.defineProperty(r.DynWinRtValue.prototype, 'arrayValues', capability); }
    assert.throws(() => exchangeView([notice, u], 2), /interface|80004002/i);
    assert.equal(exchanges, 0);
    for (mode of ['ok', 'bad-output', 'throw', 'ok']) {
        if (mode !== 'ok') { assert.throws(() => exchangeView([notice, null], 2)); continue; }
        const { filled, result } = exchangeView([notice, null], 2);
        assert.equal(filled[1], null); assert.equal(result[0], null);
        try { filled[0]('fill'); result[1]('receive'); }
        finally { g.releaseProjected(filled[0]); g.releaseProjected(result[1]); }
    }
    assert.equal(exchanges, 4);
} finally { g.releaseProjected(exchangeView); exchange.release(); notice.release(); u.release(); }
console.log(JSON.stringify({ callbacks: calls + exchanges }));
