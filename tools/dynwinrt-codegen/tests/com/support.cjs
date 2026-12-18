// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Run the same support source as the packaged entrypoint without building the addon.
const { readFileSync } = require('node:fs')
const source = readFileSync(require.resolve('../../../../bindings/js/runtime/com-support-v1.js'), 'utf8')
const createComSupport = new Function('require', `${source}\nreturn createComSupport`)(require)
module.exports = (abi) => (id) => id === '@microsoft/dynwinrt/com-support/v1' ? { createComSupport } : abi
