// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const snapshot = native.getRuntimeDiagnostics
let activeProjectedScopes = 0
module.exports.getRuntimeDiagnostics = function getRuntimeDiagnostics() {
  return snapshot(activeProjectedScopes)
}

// Support may be bundled separately from the native runtime. Keep the count
// here, not in each bundle, and never call back into a scope during a read.
const scopes = new FinalizationRegistry(() => activeProjectedScopes--)
function untrackScope(token) {
  if (scopes.unregister(token)) activeProjectedScopes--
}
Object.defineProperty(module.exports.getRuntimeDiagnostics, Symbol.for('dynwinrt.trackProjectedScope'), {
  value(scope, token) {
    scopes.register(scope, undefined, token)
    activeProjectedScopes++
    return untrackScope
  },
})
