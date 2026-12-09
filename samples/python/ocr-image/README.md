# Python OCR image

This sample reads an image with `Windows.Storage`, decodes it with
`BitmapDecoder`, and recognizes its text with `Windows.Media.Ocr`. It passes the
returned `IRandomAccessStreamWithContentType` directly to
`BitmapDecoder.create_async()`, relying on generated sub-interface acceptance
without manual `.as_interface(IRandomAccessStream)` casting.

The default run creates a local PNG containing `DYNWINRT OCR 42`, so the sample
does not require a camera, network access, or external image asset.

```powershell
.\generate.ps1 -Codegen ..\..\..\target\release\dynwinrt-codegen.exe
.\run.ps1 -Python C:\path\to\python.exe
```

Recognize another image:

```powershell
.\run.ps1 -Python C:\path\to\python.exe -Image C:\path\to\image.png
```

Custom images are accepted without assuming their contents. Use
`-Expect WORD1,WORD2` to require specific recognized words.

Windows must have an OCR language matching one of the current user's profile
languages.

After generation, install the generated project into the same interpreter used
to run the sample: `python -m pip install -e .\generated` (use that interpreter's
full path when needed). The import remains `generated`; sources now live in
`generated\src\generated`, not directly in `generated`. This sample requires
matching `dynwinrt` and `dynwinrt-codegen` builds from this checkout (or
`>=0.1.0rc25` once published) for generated sub-interface acceptance. When
upgrading from an earlier preview, regenerate the complete output and reinstall
it.
