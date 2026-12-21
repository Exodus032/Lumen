# Visual compatibility run (tests/sites/README.md): for every site in
# tests/sites/corpus.txt start target\release\lumen.exe shown without
# activation with a fresh APPDATA (theme light), wait for the page to settle,
# capture lumen's own window with PrintWindow (top of the page), post a
# WM_MOUSEWHEEL to lumen's own HWND only (no desktop input) to scroll the page
# by -ScrollPx CSS px and capture again, then kill lumen. stdout/stderr (console
# errors, panics) go to <slug>.log next to the captures.
# Outputs: <Out>\lumen\<slug>.png, <slug>-2.png, <slug>.log, and summary.tsv
# (slug, url, window scale, exited early, log lines). With -JsOff the
# directory is <Out>\lumen-nojs and lumen runs with --disable-javascript.
# `-Actions <file>`: after the settle capture, write each line to Lumen's
# stdin (the `LUMEN_AUTOMATION=1` channel: click/move/wheel/key/text/eval/
# wait-load/capture/quit; `sleep N` waits N seconds here), then capture
# <slug>-actions.png.
# Usage: powershell -File crates\shell\examples\sites.ps1 [-Only <slug>[,<slug>…]] [-JsOff] [-Settle 8] [-ScrollPx 700]
#   [-Actions <file>] [-Exe <lumen.exe>] [-Corpus tests\sites\corpus.txt] [-Out target\sites] [-Size 1280x800] [-Visible]
param(
    [string]$Exe = (Join-Path $PSScriptRoot "..\..\..\target\release\lumen.exe"),
    [string]$Corpus = (Join-Path $PSScriptRoot "..\..\..\tests\sites\corpus.txt"),
    [string]$Out = (Join-Path $PSScriptRoot "..\..\..\target\sites"),
    [string[]]$Only = @(),
    [switch]$JsOff,
    [int]$Settle = 8,
    [int]$LoadTimeout = 30,
    [int]$ScrollPx = 700,
    [string]$Size = "1280x800",
    # Outer window position (physical px): keep test windows off the primary
    # monitor; "" lets the system place them.
    [string]$Position = "1940,20",
    # Lumen runs `--headless` (a DWM-cloaked window: never on screen, never
    # activated; PrintWindow still captures it). -Visible shows the windows.
    [switch]$Visible,
    [string]$Actions = ""
)
Add-Type -ReferencedAssemblies System.Drawing @"
using System;
using System.Text;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
public static class LumenSites {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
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
    [DllImport("kernel32.dll")] static extern bool SetHandleInformation(IntPtr h, uint mask, uint flags);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool CreatePipe(out IntPtr rd, out IntPtr wr, IntPtr attrs, uint size);
    [DllImport("kernel32.dll")] static extern bool WriteFile(IntPtr h, byte[] buf, uint n, out uint written, IntPtr ov);
    public static IntPtr StdinWrite = IntPtr.Zero;
    // `LUMEN_AUTOMATION=1`: one command per line on stdin.
    public static void WriteStdin(string line) {
        if (StdinWrite == IntPtr.Zero) return;
        byte[] b = Encoding.UTF8.GetBytes(line + "\n");
        uint written;
        WriteFile(StdinWrite, b, (uint)b.Length, out written, IntPtr.Zero);
    }
    public static void CloseStdin() {
        if (StdinWrite != IntPtr.Zero) { CloseHandle(StdinWrite); StdinWrite = IntPtr.Zero; }
    }
    // Start `cmd` shown without activation (SW_SHOWNOACTIVATE: the user's
    // foreground window keeps focus), stdout and stderr into `log`, stdin
    // from a pipe (`WriteStdin`); returns the pid.
    public static int StartNoActivate(string cmd, IntPtr log) {
        SetHandleInformation(log, 1, 1);
        IntPtr inRead, inWrite;
        if (!CreatePipe(out inRead, out inWrite, IntPtr.Zero, 0)) { inRead = IntPtr.Zero; inWrite = IntPtr.Zero; }
        if (inRead != IntPtr.Zero) SetHandleInformation(inRead, 1, 1);
        var si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(si);
        si.dwFlags = 0x1 | 0x100; // STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES
        si.wShowWindow = 4;       // SW_SHOWNOACTIVATE
        si.hStdError = log; si.hStdOutput = log; si.hStdInput = inRead;
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(null, new StringBuilder(cmd), IntPtr.Zero, IntPtr.Zero, true, 0, IntPtr.Zero, null, ref si, out pi)) {
            if (inRead != IntPtr.Zero) CloseHandle(inRead);
            if (inWrite != IntPtr.Zero) CloseHandle(inWrite);
            throw new System.ComponentModel.Win32Exception();
        }
        if (inRead != IntPtr.Zero) CloseHandle(inRead);
        StdinWrite = inWrite;
        CloseHandle(pi.hThread); CloseHandle(pi.hProcess);
        return pi.dwProcessId;
    }
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out int pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    // The process's visible top-level window with the largest client area
    // (Process.MainWindowHandle can name a helper window with an empty one).
    public static IntPtr MainWindow(int pid) {
        IntPtr best = IntPtr.Zero; long bestArea = 0;
        EnumWindows((h, l) => {
            int owner; GetWindowThreadProcessId(h, out owner);
            RECT r;
            if (owner == pid && IsWindowVisible(h) && GetClientRect(h, out r)) {
                long area = (long)(r.Right - r.Left) * (r.Bottom - r.Top);
                if (area > bestArea) { bestArea = area; best = h; }
            }
            return true;
        }, IntPtr.Zero);
        return best;
    }
    public static void Capture(IntPtr h, string path) {
        RECT r; GetClientRect(h, out r);
        using (var bmp = new Bitmap(r.Right - r.Left, r.Bottom - r.Top, PixelFormat.Format32bppArgb)) {
            using (var g = Graphics.FromImage(bmp)) {
                IntPtr hdc = g.GetHdc();
                PrintWindow(h, hdc, 1 | 2); // PW_CLIENTONLY | PW_RENDERFULLCONTENT
                g.ReleaseHdc(hdc);
            }
            bmp.Save(path, ImageFormat.Png);
        }
    }
}
"@
$exe = (Resolve-Path $Exe).Path
$dir = Join-Path $Out ($(if ($JsOff) { "lumen-nojs" } else { "lumen" }))
New-Item -ItemType Directory -Force $dir | Out-Null
$dir = (Resolve-Path $dir).Path
$sites = Get-Content $Corpus | Where-Object { $_ -match '^\s*[^#\s]' } | ForEach-Object {
    $slug, $url = -split $_
    [pscustomobject]@{ Slug = $slug; Url = $url }
}
if ($Only.Count -gt 0) {
    $wanted = $Only | ForEach-Object { $_ -split ',' }
    $sites = $sites | Where-Object { $wanted -contains $_.Slug }
}
$flags = "--size=$Size" + $(if ($Position) { " --position=$Position" } else { "" }) + $(if ($JsOff) { " --disable-javascript" } else { "" }) + $(if ($Visible) { "" } else { " --headless" })
$WM_MOUSEWHEEL = 0x020A
$summary = Join-Path $dir "summary.tsv"

# Wait until lumen has reported a finished/failed load on stderr and no newer
# marker arrived for 300 ms (redirects and `<meta refresh>` load again), at
# most $LoadTimeout seconds; the settle delay then starts from the load event
# instead of from window creation, so slow pages are captured after their
# post-load scripts ran (Chromium reference captures wait for `load` too).
function Wait-Loaded([string]$logPath, $proc, [int]$timeoutS) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $markers = -1; $seen = 0
    while ($sw.ElapsedMilliseconds -lt 1000 * $timeoutS) {
        if ($proc.HasExited) { return }
        $text = ''
        try {
            # The harness's own writer handle shares ReadWrite; a plain
            # ReadAllText (share Read) would be denied, so ask for ReadWrite.
            $fs = [IO.File]::Open($logPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite)
            try { $sr = New-Object IO.StreamReader($fs); $text = $sr.ReadToEnd(); $sr.Dispose() } finally { $fs.Dispose() }
        } catch { }
        $n = ([regex]::Matches($text, 'lumen-load: tab \d+ (?:finished|failed)')).Count
        if ($n -gt 0) {
            if ($n -ne $markers) { $markers = $n; $seen = $sw.ElapsedMilliseconds }
            elseif ($sw.ElapsedMilliseconds - $seen -ge 300) { return }
        }
        Start-Sleep -Milliseconds 100
    }
}
# A partial run (-Only) replaces its sites' rows and keeps the others.
$header = "slug`turl`tscale`texited_early`tlog_lines"
$kept = @()
if ($Only.Count -gt 0 -and (Test-Path $summary)) {
    $slugs = @($sites | ForEach-Object { $_.Slug })
    $kept = @(Get-Content $summary | Select-Object -Skip 1 | Where-Object { $slugs -notcontains ($_ -split "`t")[0] })
}
@($header) + $kept | Set-Content -Encoding UTF8 $summary
# lumen prints `lumen-load:` markers on stderr (crates/shell/src/tabs.rs).
$env:LUMEN_LOG_LOAD = "1"
if ($Actions) { $env:LUMEN_AUTOMATION = "1" } else { Remove-Item Env:LUMEN_AUTOMATION -ErrorAction SilentlyContinue }
foreach ($site in $sites) {
    $app = Join-Path $env:TEMP ("lumen-sites-" + [guid]::NewGuid())
    New-Item -ItemType Directory (Join-Path $app "Lumen") | Out-Null
    [IO.File]::WriteAllText((Join-Path $app "Lumen\settings.tsv"), "version`t1`ntheme`tlight`n")
    $env:APPDATA = $app; $env:LOCALAPPDATA = $app
    $logPath = Join-Path $dir "$($site.Slug).log"
    $logFile = [IO.File]::Open($logPath, 'Create', 'Write', 'ReadWrite')
    $procId = [LumenSites]::StartNoActivate("`"$exe`" $flags $($site.Url)", $logFile.SafeFileHandle.DangerousGetHandle())
    $p = [Diagnostics.Process]::GetProcessById($procId)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ([LumenSites]::MainWindow($procId) -eq 0 -and -not $p.HasExited -and $sw.ElapsedMilliseconds -lt 10000) {
        Start-Sleep -Milliseconds 5
    }
    $h = [LumenSites]::MainWindow($procId)
    $scale = 0; $early = $false
    if ($h -ne 0) {
        Wait-Loaded $logPath $p $LoadTimeout
        Start-Sleep -Seconds $Settle
        $h2 = [LumenSites]::MainWindow($procId)
        if ($h2 -ne 0) { $h = $h2 }
        $scale = [LumenSites]::GetDpiForWindow($h) / 96.0
        $rc = New-Object LumenSites+RECT
        [void][LumenSites]::GetClientRect($h, [ref]$rc)
        $early = $p.HasExited
        if ($rc.Right -eq 0 -or $rc.Bottom -eq 0) {
            "  $($site.Slug): window $h has an empty client area (hung or gone), no capture"
        } elseif (-not $early) {
            [LumenSites]::Capture($h, (Join-Path $dir "$($site.Slug).png"))
            if ($Actions) {
                $actionFile = (Resolve-Path $Actions).Path
                foreach ($act in Get-Content $actionFile) {
                    $act = $act.Trim()
                    if (-not $act -or $act.StartsWith('#')) { continue }
                    if ($act -match '^sleep\s+([0-9.]+)$') {
                        Start-Sleep -Milliseconds ([int]([double]$Matches[1] * 1000))
                        continue
                    }
                    [LumenSites]::WriteStdin($act)
                    Start-Sleep -Milliseconds 250
                }
                Start-Sleep -Seconds 2
                $early = $p.HasExited
                if (-not $early) { [LumenSites]::Capture($h, (Join-Path $dir "$($site.Slug)-actions.png")) }
            }
            [LumenSites]::CloseStdin()
            if ($early) { } else {
            # Wheel over the middle of the page area: WHEEL_DELTA (120) is one
            # line, lumen scrolls LINE_SCROLL (100 CSS px) per line.
            $pt = New-Object LumenSites+POINT
            $pt.X = [int]($rc.Right / 2); $pt.Y = [int]($rc.Bottom / 2)
            [void][LumenSites]::ClientToScreen($h, [ref]$pt)
            $lines = [int][Math]::Round($ScrollPx / 100.0)
            $delta = (-120 * $lines) -band 0xFFFF
            $w = [IntPtr]([int64]$delta -shl 16)
            $l = [IntPtr]([int64](($pt.Y -band 0xFFFF) -shl 16) -bor ($pt.X -band 0xFFFF))
            [void][LumenSites]::PostMessageW($h, $WM_MOUSEWHEEL, $w, $l)
            Start-Sleep -Milliseconds 1500
            $early = $p.HasExited
            if (-not $early) { [LumenSites]::Capture($h, (Join-Path $dir "$($site.Slug)-2.png")) }
            }
        }
    } else {
        $early = $true
    }
    if (-not $p.HasExited) { $p.Kill() }
    $p.WaitForExit()
    $logFile.Close()
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $app -ErrorAction SilentlyContinue
    $logLines = @(Get-Content $logPath -ErrorAction SilentlyContinue).Count
    "$($site.Slug)`t$($site.Url)`t$scale`t$early`t$logLines" | Add-Content -Encoding UTF8 $summary
    "{0,-16} scale {1} exited_early {2} log {3} lines" -f $site.Slug, $scale, $early, $logLines
}
"captures in $dir"
