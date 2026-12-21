// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

export declare const DpapiScope: {
  readonly CurrentUser: 'currentUser'
  readonly LocalMachine: 'localMachine'
}
export type DpapiScope = (typeof DpapiScope)[keyof typeof DpapiScope]
export declare function protectData(data: Uint8Array, options?: {
  entropy?: Uint8Array
  description?: string
  scope?: DpapiScope
}): Buffer
export declare function unprotectData(data: Uint8Array, options?: {
  entropy?: Uint8Array
}): { data: Buffer; description: string | null }
