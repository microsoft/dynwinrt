// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

const {
  UserConsentVerifier,
  UserConsentVerifierAvailability,
} = require('./generated/index.js')

async function main() {
  const availability = await UserConsentVerifier.checkAvailabilityAsync()
  const name = UserConsentVerifierAvailability[availability] ?? `Unknown (${availability})`
  console.log(`Windows Hello availability: ${name}`)
}

main().catch((error) => {
  console.error(error)
  process.exitCode = 1
})
