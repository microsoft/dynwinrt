// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const DpapiScope = Object.freeze({ CurrentUser: 'currentUser', LocalMachine: 'localMachine' })
module.exports.DpapiScope = DpapiScope

function dpapiOptions(options, allowed) {
  if (!options || typeof options !== 'object' || Array.isArray(options) || ArrayBuffer.isView(options)) {
    throw new TypeError('Expected DPAPI options object')
  }
  for (const key of Object.keys(options)) {
    if (!allowed.includes(key)) throw new TypeError(`Unknown DPAPI option: ${key}`)
  }
  for (const key of allowed) {
    if (key in options && !Object.hasOwn(options, key)) {
      throw new TypeError(`DPAPI option '${key}' must be an own property`)
    }
  }
  const entropy = Object.hasOwn(options, 'entropy') ? options.entropy : undefined
  if (entropy !== undefined && !require('node:util').types.isUint8Array(entropy)) {
    throw new TypeError('Expected DPAPI entropy to be a Uint8Array or Buffer')
  }
  return entropy
}

module.exports.protectData = function protectData(data, options = {}) {
  const entropy = dpapiOptions(options, ['entropy', 'description', 'scope'])
  const scope = Object.hasOwn(options, 'scope') ? options.scope : undefined
  if (scope !== undefined && scope !== DpapiScope.CurrentUser && scope !== DpapiScope.LocalMachine) {
    throw new TypeError('Invalid DPAPI scope')
  }
  const description = Object.hasOwn(options, 'description') ? options.description : undefined
  if (description !== undefined && typeof description !== 'string') {
    throw new TypeError('Expected DPAPI description to be a string')
  }
  return native.win32ProtectData(data, scope === DpapiScope.LocalMachine, entropy, description)
}

module.exports.unprotectData = function unprotectData(data, options = {}) {
  const result = native.win32UnprotectData(data, dpapiOptions(options, ['entropy']))
  return { data: result.data, description: result.description ?? null }
}
