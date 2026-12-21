// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

module.exports.inspectError = function inspectError(error) {
  // Diagnostic inspection must not replace the original failure if a getter
  // throws (or a revoked Proxy is passed). Never coerce arbitrary JS values.
  function read(key) {
    try {
      return error?.[key]
    } catch {
      return undefined
    }
  }
  const hr = read('hresult')
  const last = read('win32Error')
  const stage = read('stage')
  const marker = read('dynwinrtCode')
  const surface = typeof marker === 'string' ? read('surface') : undefined
  const legacy = read('code')
  const projected =
    typeof legacy === 'string' &&
    (legacy.startsWith('DYNWINRT_SCOPE_') ||
      legacy.startsWith('ERR_SCOPE_') ||
      legacy === 'ERR_WINRT_CANCELED' ||
      legacy === 'ERR_WINRT_MEMORY_BUFFER_IN_USE')
  const code = typeof marker === 'string' ? marker : projected ? legacy : undefined
  return native.inspectError(
    Number.isInteger(hr) && hr >= -0x80000000 && hr <= 0xffffffff ? hr | 0 : undefined,
    Number.isInteger(last) && last >= 0 && last <= 0xffffffff ? last : undefined,
    typeof surface === 'string' ? surface : undefined,
    code,
    typeof stage === 'string' ? stage : undefined,
  )
}
