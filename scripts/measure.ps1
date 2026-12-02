# Measures Undertow's memory while it plays into a silent sink. Opens no window and no sound device.
#
#   pwsh scripts/measure.ps1 -Exe target\release\undertow.exe -File sample.flac [-Seconds 60]
#
# Prints peak working set and private bytes of a --probe-file run, sampled every 200 ms.
param(
    [string]$Exe = "target\release\undertow.exe",
    [Parameter(Mandatory = $true)][string]$File,
    [int]$Seconds = 60
)

$ErrorActionPreference = "Stop"
if (-not (Test-Path $Exe)) { throw "Build first: cargo build --release" }

$p = Start-Process -FilePath $Exe -ArgumentList @("--probe-file", $File, $Seconds) `
    -PassThru -WindowStyle Hidden -RedirectStandardOutput "$env:TEMP\undertow-measure.txt"
$peakWs = 0
$peakPrivate = 0
while (-not $p.HasExited) {
    $p.Refresh()
    $peakWs = [Math]::Max($peakWs, $p.WorkingSet64)
    $peakPrivate = [Math]::Max($peakPrivate, $p.PrivateMemorySize64)
    Start-Sleep -Milliseconds 200
}
Get-Content "$env:TEMP\undertow-measure.txt"
"{0,-22} {1:N1} MB" -f "peak working set", ($peakWs / 1MB)
"{0,-22} {1:N1} MB" -f "peak private bytes", ($peakPrivate / 1MB)
