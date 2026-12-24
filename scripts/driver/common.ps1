# What the driver runners share (`run.ps1` replays a script through stdin,
# `pipe.ps1` keeps a session up and talks to it over a named pipe): the checks
# that keep a driver run off the desktop and away from a real model. A runner
# dot-sources this file; it defines the functions below and nothing else.
#
#   . (Join-Path $PSScriptRoot "common.ps1")

# The repository root: two levels above this folder.
$script:DriverRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$script:DriverExe = Join-Path $script:DriverRoot "target\debug\boundless.exe"

# Builds the app with the `driver` feature and checks that the build really
# carries it; returns the exe path, or exits with 2.
#
# `cargo test` and `cargo run --example` relink the ordinary build over the
# same target\debug\boundless.exe. That build shows its window, ignores the
# driver's environment and never quits on a script, so starting it by
# mistake puts a window on the desktop for as long as it is left alone.
function Initialize-DriverBuild {
    Push-Location $script:DriverRoot
    try {
        # The build's output ends with one "Finished" line. Cargo reports
        # progress on stderr, which a strict PowerShell would take for a
        # failure: it is only the exit code that says.
        $ErrorActionPreference = "Continue"
        $build = & cargo build --features driver 2>&1 | ForEach-Object { "$_" }
        $built = $LASTEXITCODE
        $ErrorActionPreference = "Stop"
        if ($built -ne 0) {
            $build | Select-Object -Last 20 | Write-Host
            Write-Host "cargo build --features driver failed"
            exit 2
        }
    } finally {
        Pop-Location
    }

    # Only a driver build knows the hidden switch. An ordinary build would
    # show its window and ignore the script.
    & findstr /m /c:"BOUNDLESS_DRIVER_HIDDEN" $script:DriverExe | Out-Null
    if ($LASTEXITCODE -ne 0) {
        Write-Host "$($script:DriverExe) carries no UI driver; not starting it."
        exit 2
    }
    return $script:DriverExe
}

# A fresh folder for one run.
function Get-DriverScratchPath([string]$Name) {
    Join-Path $env:TEMP ("boundless-driver-" + $Name + "-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
}

# Makes `folder` a home for a driver run: the app's `BOUNDLESS_HOME`, holding
# a config.json that cannot reach a model.
#
# BOUNDLESS_HOME isolates files, but not the model credentials: the app's
# one-time migration copies the old configuration, API key included, into a
# new home that has no config.json. So in an empty home one message is a real
# paid call. This file makes the app fail to connect at once instead.
function Initialize-DriverScratch([string]$Folder) {
    New-Item -ItemType Directory -Force -Path $Folder | Out-Null
    '{"base_url": "http://127.0.0.1:9/v1", "api_key": "", "model": "probe", "reasoning_effort": "medium"}' |
        Set-Content -Encoding ascii -LiteralPath (Join-Path $Folder "config.json")
}
