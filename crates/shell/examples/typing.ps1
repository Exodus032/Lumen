# Typing end to end in the real exe (PLAN.md 10.7 "key -> presented"): start
# target\release\lumen.exe with a fresh APPDATA and LUMEN_TRACE_FRAMES=1, post
# focus, a click on the page's text field and 25 key presses to lumen's own
# window (PostMessage to its HWND only; no desktop input), then report the
# shell's key->present latencies and frame costs from its stderr trace.
# Usage: powershell -File crates\shell\examples\typing.ps1 [-Exe <lumen.exe>] [-Url <url>] [-X 560 -Y 28] [-Settle 15]
#   -X/-Y: a point in the text field in document CSS px (the probe prints
#   "text cursor at"; it clicks 20/4 px right/below of it).
param(
    [string]$Exe = (Join-Path $PSScriptRoot "..\..\..\target\release\lumen.exe"),
    [string]$Url = "https://en.wikipedia.org/wiki/Rust_(programming_language)",
    [double]$X = 560, [double]$Y = 28, [int]$Settle = 15, [int]$GapMs = 450,
    [string]$Text = "rust programming language", [string]$Log = ""
)
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class LumenPost {
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern uint MapVirtualKeyW(uint code, uint type);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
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
    // Start `cmd` shown without activation (SW_SHOWNOACTIVATE: the user's
    // foreground window keeps focus), stderr into `log`; returns the pid.
    public static int StartNoActivate(string cmd, IntPtr log) {
        SetHandleInformation(log, 1, 1);
        var si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(si);
        si.dwFlags = 0x1 | 0x100; // STARTF_USESHOWWINDOW | STARTF_USESTDHANDLES
        si.wShowWindow = 4;       // SW_SHOWNOACTIVATE
        si.hStdError = log; si.hStdOutput = log;
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(null, new StringBuilder(cmd), IntPtr.Zero, IntPtr.Zero, true, 0, IntPtr.Zero, null, ref si, out pi))
            throw new System.ComponentModel.Win32Exception();
        CloseHandle(pi.hThread); CloseHandle(pi.hProcess);
        return pi.dwProcessId;
    }
}
"@
$exe = (Resolve-Path $Exe).Path
$app = Join-Path $env:TEMP ("lumen-p4-" + [guid]::NewGuid())
New-Item -ItemType Directory $app | Out-Null
$env:APPDATA = $app; $env:LOCALAPPDATA = $app; $env:LUMEN_TRACE_FRAMES = '1'
$logPath = Join-Path $app "stderr.log"
$logFile = [IO.File]::Open($logPath, 'Create', 'Write', 'ReadWrite')
$procId = [LumenPost]::StartNoActivate("`"$exe`" --size=1920x1080 $Url", $logFile.SafeFileHandle.DangerousGetHandle())
$p = [Diagnostics.Process]::GetProcessById($procId)
$sw = [Diagnostics.Stopwatch]::StartNew()
while ($p.MainWindowHandle -eq 0 -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 5; $p.Refresh() }
$h = $p.MainWindowHandle
$scale = [LumenPost]::GetDpiForWindow($h) / 96.0
Start-Sleep -Seconds $Settle

function Post($m, $w, $l) { [void][LumenPost]::PostMessageW($h, $m, [IntPtr]$w, [IntPtr]$l) }
# WM_SETFOCUS: winit reports Focused(true) (the OS focus stays where it is).
Post 0x0007 0 0
Start-Sleep -Milliseconds 200
# Chrome height in CSS px (`chrome::CHROME_H`, no bookmarks bar).
$chrome = 76
$cx = [int](($X) * $scale); $cy = [int](($Y + $chrome) * $scale)
$lp = ($cy -shl 16) -bor $cx
# Move + press + release in one burst: posted messages are handled before
# any real mouse input in between.
# The trace logs "text-input on|off" when the page's focused text field changes.
function Focused() {
    $m = [regex]::Matches((Get-Content -Raw $logPath -ErrorAction SilentlyContinue), 'text-input (on|off)')
    $m.Count -gt 0 -and $m[$m.Count - 1].Groups[1].Value -eq 'on'
}
for ($try = 0; $try -lt 3 -and -not (Focused); $try++) {
    Post 0x0007 0 0
    Post 0x0200 0 $lp; Post 0x0201 1 $lp; Post 0x0202 0 $lp
    Start-Sleep -Seconds 4
}
"text field focused: $(Focused)"
foreach ($c in $Text.ToCharArray()) {
    $vk = [int][char]::ToUpper($c)
    $sc = [LumenPost]::MapVirtualKeyW($vk, 0)
    $down = 1 -bor ($sc -shl 16)
    $up = $down -bor (1 -shl 30) -bor (1 -shl 31)
    Post 0x0007 0 0                # WM_SETFOCUS (in case the user activated another window)
    Post 0x0100 $vk $down          # WM_KEYDOWN
    Post 0x0102 ([int]$c) $down    # WM_CHAR
    Post 0x0101 $vk $up            # WM_KEYUP
    Start-Sleep -Milliseconds $GapMs
}
Start-Sleep -Seconds 2
$p.Kill(); $p.WaitForExit()
$logFile.Close()
$stderr = [IO.File]::ReadAllText($logPath)
Remove-Item -Recurse -Force $app -ErrorAction SilentlyContinue
if ($Log) { $stderr | Set-Content -Encoding UTF8 $Log }
$lines = $stderr -split "`r?`n" | Where-Object { $_ -like 'lumen-trace:*' }
$keys = @($lines | Where-Object { $_ -match 'key\S+present ([\d.]+) ms' } | ForEach-Object { [double]($_ -replace '.*key\S+present ([\d.]+) ms.*', '$1') })
function Pct($v, $q) { if ($v.Count -eq 0) { return 0 }; $s = $v | Sort-Object; $s[[math]::Min($s.Count - 1, [math]::Floor($q * ($s.Count - 1) + 0.5))] }
"scale $scale; $($lines.Count) frames traced; $($keys.Count) keys: key->present p50 {0:N1} p90 {1:N1} max {2:N1} ms" -f (Pct $keys 0.5), (Pct $keys 0.9), (Pct $keys 1.0)
foreach ($kind in 'Page', 'Full') {
    $f = @($lines | Where-Object { $_ -match "frame $kind " })
    if ($f.Count -eq 0) { continue }
    $tot = @($f | ForEach-Object { [double]($_ -replace ".*frame $kind ([\d.]+) ms.*", '$1') })
    $pres = @($f | ForEach-Object { [double]($_ -replace '.*present ([\d.]+)\).*', '$1') })
    $chr = @($f | ForEach-Object { [double]($_ -replace '.*\(chrome ([\d.]+),.*', '$1') })
    "  $kind frames: $($f.Count), render p50 {0:N1} p90 {1:N1} ms; chrome p50 {2:N1}; present p50 {3:N1} p90 {4:N1} ms" -f (Pct $tot 0.5), (Pct $tot 0.9), (Pct $chr 0.5), (Pct $pres 0.5), (Pct $pres 0.9)
}
