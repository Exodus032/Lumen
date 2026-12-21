# Caption buttons in the real exe (PLAN.md 10.2): start target\release\lumen.exe
# shown without activation, fresh APPDATA with theme=light, then post mouse and
# non-client messages to lumen's own HWND only (no desktop input) and capture
# the window with PrintWindow after each step. Prints the WM_NCHITTEST answers
# and the color sampled in each caption button (background off the glyph,
# and the glyph's darkest/brightest pixel), and saves the captures.
# Limit: hover cannot be shown this way. Entering the window (winit) or the
# maximize button (the `sys` subclass) calls TrackMouseEvent, and with the
# real cursor elsewhere Windows posts WM_MOUSELEAVE / WM_NCMOUSELEAVE at
# once, so hover (and a press that needs hover) ends before the next paint.
# Active/inactive colors, hit testing and the leave handling are observable.
# Usage: powershell -File crates\shell\examples\frame.ps1 [-Exe <lumen.exe>] [-Out <dir>] [-Theme light]
param(
    [string]$Exe = (Join-Path $PSScriptRoot "..\..\..\target\release\lumen.exe"),
    [string]$Out = (Join-Path $PSScriptRoot "..\..\..\target\p4-integration\frame"),
    [string]$Theme = "light"
)
Add-Type -ReferencedAssemblies System.Drawing @"
using System;
using System.Text;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
public static class LumenFrame {
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO {
        public int cb; public string lpReserved, lpDesktop, lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }
    struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit,
        uint flags, IntPtr env, string dir, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    // Start `cmd` shown without activation (SW_SHOWNOACTIVATE); returns the pid.
    public static int StartNoActivate(string cmd) {
        var si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(si);
        si.dwFlags = 0x1; si.wShowWindow = 4;
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(null, new StringBuilder(cmd), IntPtr.Zero, IntPtr.Zero, false, 0, IntPtr.Zero, null, ref si, out pi))
            throw new System.ComponentModel.Win32Exception();
        CloseHandle(pi.hThread); CloseHandle(pi.hProcess);
        return pi.dwProcessId;
    }
    // The client area as PrintWindow renders it (PW_CLIENTONLY | PW_RENDERFULLCONTENT).
    public static Bitmap Capture(IntPtr h) {
        RECT r; GetClientRect(h, out r);
        var bmp = new Bitmap(r.Right - r.Left, r.Bottom - r.Top, PixelFormat.Format32bppArgb);
        using (var g = Graphics.FromImage(bmp)) {
            IntPtr hdc = g.GetHdc();
            PrintWindow(h, hdc, 1 | 2);
            g.ReleaseHdc(hdc);
        }
        return bmp;
    }
}
"@
$exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$app = Join-Path $env:TEMP ("lumen-frame-" + [guid]::NewGuid())
New-Item -ItemType Directory (Join-Path $app "Lumen") | Out-Null
[IO.File]::WriteAllText((Join-Path $app "Lumen\settings.tsv"), "version`t1`ntheme`t$Theme`n")
$env:APPDATA = $app; $env:LOCALAPPDATA = $app
$procId = [LumenFrame]::StartNoActivate("`"$exe`" --size=1000x600 about:blank")
$p = [Diagnostics.Process]::GetProcessById($procId)
$sw = [Diagnostics.Stopwatch]::StartNew()
while ($p.MainWindowHandle -eq 0 -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 5; $p.Refresh() }
$h = $p.MainWindowHandle
Start-Sleep -Seconds 2
$s = [LumenFrame]::GetDpiForWindow($h) / 96.0
$rc = New-Object LumenFrame+RECT
[void][LumenFrame]::GetClientRect($h, [ref]$rc)
$wCss = $rc.Right / $s
"dpi scale $s, client $($rc.Right)x$($rc.Bottom) device px ($wCss CSS px wide)"

# Caption layout (frame::CaptionLayout): 46 CSS px buttons at the right end of the 36 px strip.
$buttons = [ordered]@{ min = $wCss - 138; max = $wCss - 92; close = $wCss - 46 }
function Dev([double]$css) { [int][Math]::Floor($css * $s) }
function LParam([int]$x, [int]$y) { [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF)) }
function ClientL($name) { LParam (Dev ($buttons[$name] + 23)) (Dev 18) }
function ScreenL($name) {
    $pt = New-Object LumenFrame+POINT
    $pt.X = Dev ($buttons[$name] + 23); $pt.Y = Dev 18
    [void][LumenFrame]::ClientToScreen($h, [ref]$pt)
    LParam $pt.X $pt.Y
}
function Post($m, $w, $l) { [void][LumenFrame]::PostMessageW($h, $m, [IntPtr]$w, $l) }
function Hex($c) { '#{0:X2}{1:X2}{2:X2}' -f $c.R, $c.G, $c.B }
function Shot($label) {
    Start-Sleep -Milliseconds 400
    $bmp = [LumenFrame]::Capture($h)
    $bmp.Save((Join-Path $Out "$label.png"))
    $line = "{0,-22}" -f $label
    foreach ($name in $buttons.Keys) {
        # Background: 6 CSS px in from the button's top-left corner.
        $bg = $bmp.GetPixel((Dev ($buttons[$name] + 6)), (Dev 6))
        # Glyph: the pixel in the centred 10 px box farthest from the background.
        $best = $bg; $dist = -1
        for ($y = (Dev 13); $y -le (Dev 23); $y++) {
            for ($x = (Dev ($buttons[$name] + 18)); $x -le (Dev ($buttons[$name] + 28)); $x++) {
                $c = $bmp.GetPixel($x, $y)
                $d = [Math]::Abs($c.R - $bg.R) + [Math]::Abs($c.G - $bg.G) + [Math]::Abs($c.B - $bg.B)
                if ($d -gt $dist) { $dist = $d; $best = $c }
            }
        }
        $line += "  $name bg $(Hex $bg) glyph $(Hex $best)"
    }
    $bmp.Dispose()
    $line
}
$WM_SETFOCUS = 0x0007; $WM_KILLFOCUS = 0x0008; $WM_NCACTIVATE = 0x0086; $WM_NCHITTEST = 0x0084
$WM_NCMOUSEMOVE = 0x00A0; $WM_NCLBUTTONDOWN = 0x00A1; $WM_NCMOUSELEAVE = 0x02A2
$WM_MOUSEMOVE = 0x0200; $WM_LBUTTONDOWN = 0x0201; $WM_LBUTTONUP = 0x0202; $HTMAXBUTTON = 9

"WM_NCHITTEST (1 client, 2 caption, 9 max button, 12 top):"
foreach ($name in $buttons.Keys) {
    "  $name centre: " + [LumenFrame]::SendMessageW($h, $WM_NCHITTEST, [IntPtr]0, (ScreenL $name))
}
foreach ($dx in 1, 45) {
    $pt = New-Object LumenFrame+POINT; $pt.X = Dev ($buttons.max + $dx); $pt.Y = Dev 30
    [void][LumenFrame]::ClientToScreen($h, [ref]$pt)
    "  max x+$dx y=30: " + [LumenFrame]::SendMessageW($h, $WM_NCHITTEST, [IntPtr]0, (LParam $pt.X $pt.Y))
}

Shot "00-inactive"
# winit reports Focused(true) once the window is both active and focused.
Post $WM_NCACTIVATE 1 ([IntPtr]0); Post $WM_SETFOCUS 0 ([IntPtr]0); Shot "01-active"
Post $WM_MOUSEMOVE 0 (ClientL "min"); Shot "02-min-hover"
Post $WM_LBUTTONDOWN 1 (ClientL "min"); Shot "03-min-pressed"
# Release outside the button: no click (the window must stay restored).
Post $WM_MOUSEMOVE 1 (LParam (Dev 500) (Dev 300)); Post $WM_LBUTTONUP 0 (LParam (Dev 500) (Dev 300))
Shot "04-min-released-outside"
"  iconic after release outside: $([LumenFrame]::IsIconic($h))"
Post $WM_MOUSEMOVE 0 (ClientL "close"); Shot "05-close-hover"
Post $WM_LBUTTONDOWN 1 (ClientL "close"); Shot "06-close-pressed"
Post $WM_MOUSEMOVE 1 (LParam (Dev 500) (Dev 300)); Post $WM_LBUTTONUP 0 (LParam (Dev 500) (Dev 300))
Shot "07-close-released-outside"
Post $WM_NCMOUSEMOVE $HTMAXBUTTON (ScreenL "max"); Shot "08-max-hover"
Post $WM_NCLBUTTONDOWN $HTMAXBUTTON (ScreenL "max"); Shot "09-max-pressed"
Post $WM_NCMOUSELEAVE 0 ([IntPtr]0); Shot "10-max-left"
"  zoomed after press + leave: $([LumenFrame]::IsZoomed($h))"
# From the max button (non-client) straight onto minimize (client): Windows
# sends the client move, then WM_NCMOUSELEAVE.
Post $WM_NCMOUSEMOVE $HTMAXBUTTON (ScreenL "max")
Post $WM_MOUSEMOVE 0 (ClientL "min"); Post $WM_NCMOUSELEAVE 0 ([IntPtr]0); Shot "11-max-then-min-hover"
Post $WM_MOUSEMOVE 0 (LParam (Dev 500) (Dev 300)); Post $WM_KILLFOCUS 0 ([IntPtr]0)
Post $WM_NCACTIVATE 0 ([IntPtr]0); Shot "12-inactive-again"
$p.Kill()
Start-Sleep -Milliseconds 300
Remove-Item -Recurse -Force $app -ErrorAction SilentlyContinue
"captures in $Out"
