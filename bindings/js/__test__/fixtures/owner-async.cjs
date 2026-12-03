// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

'use strict'

const INFO_IID = '00000036-0000-0000-c000-000000000046'
const STRINGABLE_IID = '96369f54-8eb6-48f0-abce-c1b211e627c3'
const ACTION_COMPLETED_IID = 'a4ed5c81-76c9-40bd-8be6-b1d90fb20ae7'
const OPERATION_COMPLETED_PIID = 'fcdcf02c-e5d8-4478-915a-4d90b74b83a5'
const ACTION_PROGRESS_COMPLETED_PIID = '9c029f91-cc84-44fd-ac26-0a6c4e555281'
const OPERATION_PROGRESS_COMPLETED_PIID = 'e85df41d-6aa7-46e3-a8e2-f009d840c627'
const ACTION_PROGRESS_PIID = '6d844858-0cff-4590-ae89-95a5a5c8b4b8'
const OPERATION_PROGRESS_PIID = '55690902-0aab-421a-8778-f8ce5026d758'

const SOURCE_IIDS = {
  action: '970dd88b-f056-4a63-a5a2-f41236e11215',
  actionWithProgress: '7b57c16b-b4f2-4c9d-9e5b-2c44a1db6d11',
  operationString: '54ef1047-98b5-4e0e-87c2-07d6d5ab2c31',
  operationObject: '4b9c43e2-c1b1-4a70-8d95-6c1d305b42a9',
  operationWithProgress: '3c1f9c2e-8a63-4f16-a0e9-9d72b3e5814c',
}

// Device-free native WinRT async fixtures backed by owner-thread
// DynWinRtImplementation. Any foreign-thread GetResults call fails with
// RPC_E_WRONG_THREAD (0x8001010E) before entering JavaScript.
function createOwnerAsync(
  runtime,
  { kind = 'action', completed = false, fail = false, resultText = 'owner-result' } = {},
) {
  const { DynWinRtType: T, DynWinRtMethodSig: Sig, DynWinRtValue: V, WinGuid } = runtime
  const infoIid = WinGuid.parse(INFO_IID)
  const stringableIid = WinGuid.parse(STRINGABLE_IID)
  const statusType = T.enumType('Windows.Foundation.AsyncStatus')

  const plan = (name, iid, methods, requires = []) =>
    runtime.DynWinRtInterfacePlan.create(
      name,
      T.interface(iid),
      methods.map(([methodName, signature], index) => ({
        name: methodName,
        signature,
        vtableIndex: 6 + index,
      })),
      requires,
    )

  let asyncType
  let completedHandlerIid
  let progressHandlerIid = null
  let resultType = null
  let hasProgress = false

  if (kind === 'action') {
    asyncType = T.iAsyncAction()
    completedHandlerIid = WinGuid.parse(ACTION_COMPLETED_IID)
  } else if (kind === 'actionWithProgress') {
    hasProgress = true
    const progressType = T.u32()
    asyncType = T.iAsyncActionWithProgress(progressType)
    completedHandlerIid = T.parameterized(WinGuid.parse(ACTION_PROGRESS_COMPLETED_PIID), [progressType]).iid()
    progressHandlerIid = T.parameterized(WinGuid.parse(ACTION_PROGRESS_PIID), [progressType]).iid()
  } else if (kind === 'operationString') {
    resultType = T.hstring()
    asyncType = T.iAsyncOperation(resultType)
    completedHandlerIid = T.parameterized(WinGuid.parse(OPERATION_COMPLETED_PIID), [resultType]).iid()
  } else if (kind === 'operationObject') {
    resultType = T.interface(stringableIid)
    asyncType = T.iAsyncOperation(resultType)
    completedHandlerIid = T.parameterized(WinGuid.parse(OPERATION_COMPLETED_PIID), [resultType]).iid()
  } else if (kind === 'operationWithProgress') {
    hasProgress = true
    resultType = T.hstring()
    const progressType = T.u32()
    asyncType = T.iAsyncOperationWithProgress(resultType, progressType)
    completedHandlerIid = T.parameterized(WinGuid.parse(OPERATION_PROGRESS_COMPLETED_PIID), [
      resultType,
      progressType,
    ]).iid()
    progressHandlerIid = T.parameterized(WinGuid.parse(OPERATION_PROGRESS_PIID), [resultType, progressType]).iid()
  } else {
    throw new Error(`Unknown owner-async kind: ${kind}`)
  }

  const completedHandlerType = T.delegate(completedHandlerIid)
  const completedInvokeSig = new Sig().addIn(asyncType).addIn(statusType)
  const getResultsSig = resultType ? new Sig().addOut(resultType) : new Sig()
  const asyncMethods = []
  if (hasProgress) {
    const progressHandlerType = T.delegate(progressHandlerIid)
    asyncMethods.push(
      ['put_Progress', new Sig().addIn(progressHandlerType)],
      ['get_Progress', new Sig().addOut(progressHandlerType)],
    )
  }
  asyncMethods.push(
    ['put_Completed', new Sig().addIn(completedHandlerType)],
    ['get_Completed', new Sig().addOut(completedHandlerType)],
    ['GetResults', getResultsSig],
  )

  const putCompletedSlot = hasProgress ? 8 : 6
  const getCompletedSlot = hasProgress ? 9 : 7
  const getResultsSlot = hasProgress ? 10 : 8

  const asyncPlan = plan(`OwnerAsync.${kind}`, asyncType.iid(), asyncMethods, [infoIid])
  const infoPlan = plan('IAsyncInfo', infoIid, [
    ['get_Id', new Sig().addOut(T.u32())],
    ['get_Status', new Sig().addOut(statusType)],
    ['get_ErrorCode', new Sig().addOut(T.hresult())],
    ['Cancel', new Sig()],
    ['Close', new Sig()],
  ])

  const sourceIid = WinGuid.parse(SOURCE_IIDS[kind])
  const startSig = new Sig().addOut(asyncType)
  const source = T.registerInterface(`ITestOwnerAsyncSource_${kind}`, sourceIid).addMethod('Start', startSig)
  const sourcePlan = plan(`ITestOwnerAsyncSource_${kind}`, sourceIid, [['Start', startSig]])

  // Optional non-agile return object for operationObject: proves GetResults
  // returns apartment-local objects directly without RoGetAgileReference.
  let payloadOwner = null
  let payloadIdentity = null
  let payloadView = null
  if (kind === 'operationObject') {
    const stringablePlan = plan('Windows.Foundation.IStringable', stringableIid, [
      ['ToString', new Sig().addOut(T.hstring())],
    ])
    payloadOwner = runtime.DynWinRtImplementation.create([stringablePlan], () => [V.hstring(resultText)])
    payloadIdentity = payloadOwner.toValue()
    payloadView = payloadIdentity.cast(stringableIid)
  }

  let progressHandler = null
  let completedHandler = null
  let resultCalls = 0
  const statusNumber = () => (completed ? (fail ? 3 : 1) : 0)
  const statusValue = () => V.enumValue(statusType, statusNumber())
  const notify = () =>
    completedHandler.invokeDelegate(completedHandlerIid, completedInvokeSig, [operation, statusValue()])

  const owner = runtime.DynWinRtImplementation.create([asyncPlan, infoPlan, sourcePlan], (iface, slot, args) => {
    if (iface === 2) return [identity]
    if (iface === 0) {
      if (hasProgress && slot === 6) {
        progressHandler?.release()
        progressHandler = args[0]
      } else if (hasProgress && slot === 7) {
        return [progressHandler ?? V.nullValue()]
      } else if (slot === putCompletedSlot) {
        completedHandler?.release()
        completedHandler = args[0]
        if (completed) notify()
      } else if (slot === getCompletedSlot) {
        return [completedHandler ?? V.nullValue()]
      } else if (slot === getResultsSlot) {
        resultCalls += 1
        if (!completed || fail) throw new Error(`owner ${kind} GetResults failed`)
        if (kind === 'operationString' || kind === 'operationWithProgress') {
          return [V.hstring(resultText)]
        }
        if (kind === 'operationObject') {
          return [payloadView]
        }
      }
    } else {
      if (slot === 6) return [V.u32(1)]
      if (slot === 7) return [statusValue()]
      if (slot === 8) return [V.hresult(completed && fail ? 0x80004005 | 0 : 0)]
    }
    return []
  })

  const identity = owner.toValue()
  const sourceView = identity.cast(sourceIid)
  const operation = source.method(6).invoke(sourceView, [])
  sourceView.release()

  return {
    operation,
    completedHandlerIid,
    get handler() {
      return completedHandler
    },
    finish() {
      completed = true
      notify()
    },
    markCompleted() {
      completed = true
      return statusNumber()
    },
    get resultCalls() {
      return resultCalls
    },
    dispose() {
      owner.dispose()
      progressHandler?.release()
      completedHandler?.release()
      identity.release()
      operation.release()
      payloadOwner?.dispose()
      payloadView?.release()
      payloadIdentity?.release()
    },
  }
}

module.exports = createOwnerAsync
