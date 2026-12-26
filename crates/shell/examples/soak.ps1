# Soak run: leaves pages open for a long time and writes down once a minute
# what each browser has in use, to find what grows without end. One headless
# Lumen per page, side by side, each with a fresh profile. All of them end
# with this script, also when it is interrupted.
# Output: one line per minute with the private MB of each page, the browser's
# and its helpers' together (the automation command `memory` says how they
# divide, and what they share), then the
# processor seconds each page used.
# Usage: powershell -File crates\shell\examples\soak.ps1 [-Minutes 20]
#   [-Exe <lumen.exe>] [-Size 1280x900] <url> [<url> …]
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory, ValueFromRemainingArguments)][string[]]$Urls,
    [int]$Minutes = 20,
    [string]$Exe = (Join-Path $PSScriptRoot "..\..\..\target\release\lumen.exe"),
    [string]$Size = "1280x900"
)
$ErrorActionPreference = "Stop"
$Exe = (Resolve-Path $Exe).Path
$root = Join-Path ([IO.Path]::GetTempPath()) "lumen-soak-$PID"
$runs = @()
# Lumen may have helper processes: the numbers are those of the whole tree.
function Tree($run) {
    $all = Get-CimInstance Win32_Process -Property ProcessId, ParentProcessId
    $ids = @($run.Process.Id)
    for ($i = 0; $i -lt $ids.Count; $i++) {
        $ids += @($all | Where-Object { $_.ParentProcessId -eq $ids[$i] } | ForEach-Object { [int]$_.ProcessId })
    }
    Get-Process -Id $ids -ErrorAction SilentlyContinue
}
try {
    foreach ($url in $Urls) {
        $dir = Join-Path $root $runs.Count
        $start = New-Object Diagnostics.ProcessStartInfo $Exe, "--headless --size=$Size `"$url`""
        $start.UseShellExecute = $false
        $start.RedirectStandardInput = $true
        foreach ($name in "APPDATA", "LOCALAPPDATA") {
            $start.EnvironmentVariables[$name] = (New-Item -ItemType Directory -Force (Join-Path $dir $name)).FullName
        }
        $start.EnvironmentVariables["LUMEN_AUTOMATION"] = "1"
        $runs += [pscustomobject]@{ Url = $url; Process = [Diagnostics.Process]::Start($start) }
    }
    $runs | ForEach-Object { $_.Url }
    for ($minute = 1; $minute -le $Minutes; $minute++) {
        Start-Sleep -Seconds 60
        $row = foreach ($run in $runs) {
            if ($run.Process.HasExited) { "ended" }
            else { [int]((Tree $run | Measure-Object PrivateMemorySize64 -Sum).Sum / 1MB) }
        }
        "{0,3} min  {1}" -f $minute, ($row -join "  ")
    }
    $row = foreach ($run in $runs) { [int](Tree $run | Measure-Object CPU -Sum).Sum }
    "cpu s    " + ($row -join "  ")
}
finally {
    foreach ($run in $runs) {
        if (-not $run.Process.HasExited) { $run.Process.Kill(); [void]$run.Process.WaitForExit(5000) }
    }
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}
