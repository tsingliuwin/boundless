# Runs one UI driver script hidden, and never leaves the app running or
# showing.
#
#   powershell -File scripts/driver/run.ps1 <script> [scratch folder] [timeout seconds]
#
#   powershell -File scripts/driver/run.ps1 smoke
#   powershell -File scripts/driver/run.ps1 explorer
#
# `<script>` is a file name in scripts/driver (or any script path).
#
# Why a runner: `cargo test` and `cargo run --example` relink the ordinary
# build over target/debug/boundless.exe. That build shows its window, ignores
# the driver's environment and never quits on a script — so starting it by
# mistake puts a window on the desktop for as long as it is left alone. The
# runner therefore:
#
#   1. builds the app with the `driver` feature,
#   2. checks the build really carries the driver, and refuses to start it
#      otherwise,
#   3. points BOUNDLESS_HOME at a scratch folder holding a config.json that
#      cannot reach a model (an empty one gets the real provider settings
#      copied in on first run, key included),
#   4. stops the app if it has not quit when the script is done or the time
#      is up.
#
# Steps 1 to 3 are common.ps1's: pipe.ps1, which keeps a session up to send
# commands in batches instead of replaying one script, starts the app the
# same way.
#
# Prints the app's exit code and how many commands came back ok, then the
# lines that were not ok replies (panics, errors). Exits with the app's exit
# code, or 124 for a timeout and 2 for a setup fault.

param(
    [Parameter(Mandatory = $true)][string]$Script,
    [string]$Scratch = "",
    [int]$TimeoutSeconds = 120
)

$ErrorActionPreference = "Stop"
. (Join-Path $PSScriptRoot "common.ps1")

# A bare name is one of the scripts here, without its extension.
$wanted = if ([IO.Path]::GetExtension($Script)) { $Script } else { "$Script.txt" }
$scriptPath = if (Test-Path -LiteralPath $wanted) {
    (Resolve-Path -LiteralPath $wanted).Path
} else {
    Join-Path $PSScriptRoot $wanted
}
if (-not (Test-Path -LiteralPath $scriptPath)) {
    Write-Host "no driver script at $scriptPath"
    exit 2
}
if (-not $Scratch) {
    $Scratch = Get-DriverScratchPath ([IO.Path]::GetFileNameWithoutExtension($scriptPath))
}
Initialize-DriverScratch $Scratch

# 1. and 2. The driver build, checked.
$exe = Initialize-DriverBuild

# 3. Hidden, scripted, in the scratch folder.
$env:BOUNDLESS_DRIVER_HIDDEN = "1"
$env:GPUI_KIT_DRIVER = "stdin"
$env:BOUNDLESS_HOME = $Scratch
$out = Join-Path $Scratch "driver-out.log"
$err = Join-Path $Scratch "driver-err.log"
$app = Start-Process -FilePath $exe `
    -RedirectStandardInput $scriptPath -RedirectStandardOutput $out -RedirectStandardError $err `
    -WindowStyle Hidden -PassThru

# Reading the handle here lets the exit code be read after the wait
# (Windows PowerShell 5.1 loses it otherwise).
$null = $app.Handle

# 4. However it ends, it ends here.
if ($app.WaitForExit($TimeoutSeconds * 1000)) {
    $app.Refresh()
    $code = $app.ExitCode
} else {
    Stop-Process -Id $app.Id -Force
    $code = 124
    Write-Host "TIMED OUT after $TimeoutSeconds s and was stopped."
}

$lines = @(Get-Content -LiteralPath $out -Encoding UTF8)
$replies = @($lines | Where-Object { $_.StartsWith("{") })
$ok = @($replies | Where-Object { $_ -match '"ok":\s*true' }).Count
$bad = @($replies | Where-Object { $_ -match '"ok":\s*false' }).Count
# The window's own visibility, from the reply that lists windows (the
# elements a `find` lists have a field of the same name).
$shown = @($replies | Where-Object { $_ -match '"windows":' -and $_ -match '"visible":\s*true' }).Count
Write-Host ("exit code {0}; {1} commands ok, {2} not ok; scratch: {3}" -f $code, $ok, $bad, $Scratch)
if ($shown -gt 0) {
    Write-Host "WARNING: a window reported itself visible."
}
$rest = @($lines | Where-Object { -not $_.StartsWith("{") -and $_ -notmatch '^\[updater ' })
if ($rest.Count -gt 0) {
    Write-Host "other output:"
    $rest | Select-Object -First 20 | ForEach-Object { Write-Host "  $_" }
}
$errLines = @(Get-Content -LiteralPath $err -ErrorAction SilentlyContinue)
if ($errLines.Count -gt 0) {
    Write-Host "stderr:"
    $errLines | Select-Object -First 20 | ForEach-Object { Write-Host "  $_" }
}
exit $code
