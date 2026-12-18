# Copyright (c) Microsoft Corporation.
# Licensed under the MIT License.

# A disconnected desktop can supply a valid DC but reject screen copies.
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class DesktopProbe {
    [DllImport("user32.dll")] static extern IntPtr GetDC(IntPtr window);
    [DllImport("user32.dll")] static extern int ReleaseDC(IntPtr window, IntPtr dc);
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleDC(IntPtr dc);
    [DllImport("gdi32.dll")] static extern IntPtr CreateCompatibleBitmap(IntPtr dc, int w, int h);
    [DllImport("gdi32.dll")] static extern IntPtr SelectObject(IntPtr dc, IntPtr bitmap);
    [DllImport("gdi32.dll")] static extern bool DeleteObject(IntPtr bitmap);
    [DllImport("gdi32.dll")] static extern bool DeleteDC(IntPtr dc);
    [DllImport("gdi32.dll", SetLastError = true)]
    static extern bool BitBlt(IntPtr dst, int x, int y, int w, int h, IntPtr src, int sx, int sy, uint rop);

    public static bool Unavailable() {
        IntPtr screen = GetDC(IntPtr.Zero);
        if (screen == IntPtr.Zero) throw new Exception("GetDC failed");
        IntPtr dc = IntPtr.Zero, bitmap = IntPtr.Zero, old = IntPtr.Zero;
        try {
            dc = CreateCompatibleDC(screen);
            bitmap = CreateCompatibleBitmap(screen, 2, 2);
            if (dc == IntPtr.Zero || bitmap == IntPtr.Zero) throw new Exception("Desktop probe setup failed");
            old = SelectObject(dc, bitmap);
            if (old == IntPtr.Zero) throw new Exception("SelectObject failed");
            return !BitBlt(dc, 0, 0, 2, 2, screen, 0, 0, 0x00cc0020) && Marshal.GetLastWin32Error() == 6;
        } finally {
            if (old != IntPtr.Zero) SelectObject(dc, old);
            if (bitmap != IntPtr.Zero) DeleteObject(bitmap);
            if (dc != IntPtr.Zero) DeleteDC(dc);
            ReleaseDC(IntPtr.Zero, screen);
        }
    }
}
'@
if (-not [DesktopProbe]::Unavailable()) {
    throw 'Native desktop BitBlt did not reproduce ERROR_INVALID_HANDLE'
}
