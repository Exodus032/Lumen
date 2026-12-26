# Real-exe measurement (PLAN.md 10.1): start target\release\lumen.exe (or -Exe) with a fresh APPDATA,
# report window-handle time, private bytes/working set/threads after -Settle s, CPU over -Idle s.
# Private bytes are those of the browser and its helper processes.
# Usage: powershell -File crates\shell\examples\measure.ps1 [-Exe <lumen.exe>] -Urls <url...> -Settle 25 -Idle 20
param([string[]]$Urls = @(), [int]$Settle = 25, [int]$Idle = 20,
    [string]$Exe = (Join-Path $PSScriptRoot "..\..\..\target\release\lumen.exe"))
$exe = $Exe
function Private($process) {
    $ids = @($process.Id) + @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($process.Id)" | ForEach-Object { [int]$_.ProcessId })
    (Get-Process -Id $ids -ErrorAction SilentlyContinue | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB
}
$app = Join-Path $env:TEMP ("lumen-p4-" + [guid]::NewGuid())
New-Item -ItemType Directory $app | Out-Null
$psi = New-Object System.Diagnostics.ProcessStartInfo $exe
$psi.Arguments = ((@('--size=1920x1080') + $Urls) -join ' ')
$psi.UseShellExecute = $false
$psi.RedirectStandardError = $true
$psi.EnvironmentVariables['APPDATA'] = $app
$psi.EnvironmentVariables['LOCALAPPDATA'] = $app
$sw = [Diagnostics.Stopwatch]::StartNew()
$p = [Diagnostics.Process]::Start($psi)
$null = $p.StandardError.ReadToEndAsync()
while ($p.MainWindowHandle -eq 0 -and $sw.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 2; $p.Refresh() }
$win = $sw.ElapsedMilliseconds
Start-Sleep -Milliseconds 1500; $p.Refresh()
"window handle after $win ms; private @1.5s {0:N1} MB; threads {1}" -f (Private $p), $p.Threads.Count
Start-Sleep -Seconds $Settle; $p.Refresh()
$cpu0 = $p.TotalProcessorTime.TotalMilliseconds
$cs0 = ($p.Threads | ForEach-Object { $_.TotalProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
"settled @$($Settle+1.5)s: private {0:N1} MB, ws {1:N1} MB, threads {2}, cpu so far {3:N0} ms" -f (Private $p), ($p.WorkingSet64/1MB), $p.Threads.Count, $cpu0
Start-Sleep -Seconds $Idle; $p.Refresh()
"idle ${Idle}s: cpu {0:N0} ms" -f ($p.TotalProcessorTime.TotalMilliseconds - $cpu0)
$p.Threads | ForEach-Object { "  thread {0} state {1} cpu {2:N0} ms" -f $_.Id, $_.ThreadState, $_.TotalProcessorTime.TotalMilliseconds }
$p.Kill()
Remove-Item -Recurse -Force $app -ErrorAction SilentlyContinue
