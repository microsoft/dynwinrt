// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'

const root = fileURLToPath(new URL('..', import.meta.url))
const generated = (...parts: string[]) => readFileSync(join(root, '.winapp', 'bindings', ...parts), 'utf8')

test('the production sample contains no handwritten IIDs, method tables, or async erasure', () => {
    for (const name of ['main.ts', 'cli.ts', 'runtime.ts', 'model.ts']) {
        const source = readFileSync(join(root, name), 'utf8')
        assert.doesNotMatch(source, /DynWinRt(?:MethodSig|Type|Value)|WinGuid|registerInterface|activationFactory|methodByName/)
        assert.doesNotMatch(source, /\.method\(\d+\)|\.toPromise\(|IStringable|@microsoft\/dynwinrt\/(?:com|win32)/)
    }
    const runtime = readFileSync(join(root, 'runtime.ts'), 'utf8')
    assert.match(runtime, /roInitialize\(1\)/)
    assert.match(runtime, /if \(!hasPackageIdentity\(\)\) \{[\s\S]*?initWinappsdk\(1, 8\)/)
    assert.ok(runtime.indexOf('roInitialize(1)') < runtime.indexOf('initWinappsdk(1, 8)'))
    assert.match(runtime, /new FileOpenPicker\(\{ value: 0n \}\)/)
    assert.match(runtime, /result\.path/)
    assert.match(runtime, /BitmapPixelFormat\.Bgra8, BitmapAlphaMode\.Premultiplied/)
    assert.doesNotMatch(runtime, /roUninitialize|shutdownWinappsdk/)
})

test('StorageFile.OpenAsync has the closed IAsyncOperation<IRandomAccessStream> contract', () => {
    const registration = generated('windows', 'storage', 'IStorageFile.js')
    const signature = registration.split('\n').find((line) => line.includes('.addMethod("OpenAsync",'))
    assert.ok(signature)
    assert.match(signature, /addOut\(_T\.iAsyncOperation\(_T\.interface\(WinGuid\.parse\('905a0fe1-bc53-11df-8c49-001e4fc686da'/)
    assert.match(generated('windows', 'storage', 'StorageFile.js'), /_mIStorageFile\(8\)\.invokeI32\(this\._obj, accessMode\)/)
    assert.match(generated('windows', 'storage', 'StorageFile.d.ts'), /openAsync\(accessMode: FileAccessMode, signal\?: AbortSignal\): Promise<IRandomAccessStream>/)
})

test('decoder and ImageBuffer dispatch match the pinned complete metadata tables', () => {
    const decoder = generated('windows', 'graphics', 'imaging', 'BitmapDecoder.js')
    assert.match(decoder, /\.addMethod\("GetDecoderInformationEnumerator"/)
    assert.match(decoder, /_fb\$BitmapDecoder\$s_IBitmapDecoderStatics\(14\)\.invokeObj\(\(stream /)
    assert.match(decoder, /const _rt_BitmapDecoder = .*DynWinRtType\.runtimeClass\('Windows\.Graphics\.Imaging\.BitmapDecoder'/)
    assert.match(decoder, /\.addMethod\("CreateAsync", .*\.addOut\(_T\.iAsyncOperation\(_rt_BitmapDecoder\(\)\)\)/)
    const frame = generated('windows', 'graphics', 'imaging', 'IBitmapFrameWithSoftwareBitmap.js')
    assert.match(frame, /const _rt_SoftwareBitmap = .*DynWinRtType\.runtimeClass\('Windows\.Graphics\.Imaging\.SoftwareBitmap'/)
    for (const name of ['GetSoftwareBitmapAsync', 'GetSoftwareBitmapConvertedAsync']) {
        const signature = frame.split('\n').find((line) => line.includes(`.addMethod("${name}",`))
        assert.ok(signature)
        assert.match(signature, /addOut\(_T\.iAsyncOperation\(_rt_SoftwareBitmap\(\)\)\)/)
    }
    const image = generated('microsoft', 'graphics', 'imaging', 'ImageBuffer.js')
    assert.match(image, /\.addMethod\("CreateForBuffer"/)
    assert.match(image, /\.addMethod\("CreateForSoftwareBitmap", .*\.addIn\(_rt_SoftwareBitmap\(\)\)\.addOut\(_rt_ImageBuffer\(\)\)/)
    assert.match(image, /_fb\$ImageBuffer\$s_IImageBufferStatics\(7\)\.invokeObj\(\(softwareBitmap /)
})

test('the picker uses a metadata-defined WindowId and typed nullable-result conversion', () => {
    const picker = generated('microsoft', 'windows', 'storage', 'pickers', 'FileOpenPicker.js')
    assert.match(picker, /\.addMethod\("CreateInstance", .*\.addIn\(_T\.structType\('Microsoft\.UI\.WindowId', \[_T\.u64\(\)\]\)\)/)
    assert.match(picker, /pickSingleFileAsync\(signal\)/)
    assert.match(picker, /v\.isNull\(\) \? null : .*PickFileResult/)
    assert.match(generated('microsoft', 'windows', 'storage', 'pickers', 'PickFileResult.d.ts'), /get path\(\): string/)
})

test('AI async results and recognized lines remain typed rather than Object/IStringable', () => {
    const text = generated('microsoft', 'windows', 'ai', 'imaging', 'TextRecognizer.d.ts')
    assert.match(text, /ensureReadyAsync\(signal\?: AbortSignal\): WinRTAsyncWithProgress<AIFeatureReadyResult, number>/)
    assert.match(text, /createAsync\(signal\?: AbortSignal\): Promise<TextRecognizer>/)
    assert.match(text, /recognizeTextFromImageAsync\(imageBuffer: ImageBuffer, signal\?: AbortSignal\): Promise<RecognizedText>/)
    const recognized = generated('microsoft', 'windows', 'ai', 'imaging', 'RecognizedText.js')
    assert.match(recognized, /addOut\(DynWinRtType\.arrayType\(DynWinRtType\.runtimeClass\('Microsoft\.Windows\.AI\.Imaging\.RecognizedLine'/)
    assert.doesNotMatch(recognized, /IStringable/)
})

test('the pure model helpers only load generated enum modules, never the addon', () => {
    const model = readFileSync(join(root, 'model.ts'), 'utf8')
    const enums = ['AIFeatureReadyState', 'AIFeatureReadyResultState']
    const imports = model.matchAll(/^import (?!type ).* from ['"](#winapp\/bindings[^'"]+)['"]/gm)
    assert.deepEqual(Array.from(imports, (match) => match[1]).sort(),
        enums.map((name) => `#winapp/bindings/microsoft/windows/ai/${name}`).sort())
    for (const name of enums) {
        assert.doesNotMatch(generated('microsoft', 'windows', 'ai', `${name}.js`), /require\(|from ['"]@microsoft\/dynwinrt/)
    }
})
