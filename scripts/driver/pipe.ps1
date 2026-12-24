# Keeps one hidden driver build of the app running and sends it commands in
# batches over the driver's named pipe, to explore the UI a step at a time:
# look at a screenshot, then decide what to click next, with the app keeping
# its state in between. `run.ps1` feeds a whole script through stdin instead,
# and the app quits when the script ends.
#
#   powershell -File scripts/driver/pipe.ps1 start [-MaxMinutes 30] [-Scratch folder]
#   powershell -File scripts/driver/pipe.ps1 send "click id:zoom-fit" "wait 300" "screenshot C:/Temp/a.png"
#   powershell -File scripts/driver/pipe.ps1 send -Script steps.txt
#   powershell -File scripts/driver/pipe.ps1 status
#   powershell -File scripts/driver/pipe.ps1 stop
#
# `send` takes its commands on the command line, in a script file (one command
# per line, `#` starts a comment), or both. It prints one line of JSON per
# command and exits with 1 when any came back other than ok. Double quotes in
# a command are dropped on the way through `powershell -File`, so a command
# such as `click label:"Save as"` goes in a script file.
#
# The session is one app process, so each `send` finds the UI as the last one
# left it: the board that is open, the panels that are out. `start` is refused
# while a session runs, and `status` says whether one does. Pass `-Scratch`
# to `start` to keep a workspace between sessions; its config.json is written
# again at each start.
#
# The safeguards are run.ps1's, from common.ps1: the build is made with the
# `driver` feature and checked, the home is a scratch folder whose config
# cannot reach a model, and the window opens hidden. Nor does the app outlive
# the session: `stop` ends it, and so does the watch `start` leaves behind
# once `MaxMinutes` pass without one. While the session runs it holds
# target\debug\boundless.exe, which `cargo test` and `cargo run` then cannot
# relink: stop the session before a build.
#
# Exits with 2 for a setup fault, 1 for a command that was not ok or an app
# that is gone, and 0 otherwise.

# `-MaxMinutes`, `-Script` and `-Scratch` are passed by name: every positional
# argument after the action is a command for `send`.
[CmdletBinding(PositionalBinding = $false)]
param(
    [Parameter(Mandatory = $true, Position = 0)][string]$Action,
    [Parameter(Position = 1, ValueFromRemainingArguments = $true)][string[]]$Commands = @(),
    [string]$Script = "",
    [string]$Scratch = "",
    [int]$MaxMinutes = 30
)

. (Join-Path $PSScriptRoot "common.ps1")
$ErrorActionPreference = "Stop"

if (@("start", "send", "status", "stop") -notcontains $Action) {
    Write-Host "usage: pipe.ps1 start|send|status|stop; see the top of this file."
    exit 2
}

# Where `start` records the session: `send` and `stop` are other processes.
$statePath = Join-Path $env:TEMP "boundless-driver-pipe.json"

# The process a session recorded, or $null when it is gone, or when its id
# now belongs to some other process, one that started at another time.
function Get-RecordedProcess([int]$ProcessId, [string]$Started, [string]$Name) {
    $process = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if (-not $process -or $process.ProcessName -ne $Name) { return $null }
    if ([Math]::Abs(($process.StartTime - [DateTime]::Parse($Started)).TotalSeconds) -ge 2) {
        return $null
    }
    # Reading the handle here lets the exit code be read after a wait
    # (Windows PowerShell 5.1 loses it otherwise).
    try { $null = $process.Handle } catch { }
    return $process
}

function Read-Session {
    if (-not (Test-Path -LiteralPath $statePath)) { return $null }
    Get-Content -Raw -Encoding UTF8 -LiteralPath $statePath | ConvertFrom-Json
}

# A connection to the session's driver, or $null when none was made in time.
function Open-SessionPipe($session, [int]$timeoutMs) {
    $client = New-Object System.IO.Pipes.NamedPipeClientStream(
        ".", $session.pipe, [System.IO.Pipes.PipeDirection]::InOut)
    try { $client.Connect($timeoutMs) } catch { $client.Dispose(); return $null }
    return $client
}

# Sends `lines` to the session: `Replies` holds what came back, one line per
# command, and `NotOk` counts those other than ok, or is -1 when the app
# could not be reached or stopped replying.
function Send-SessionLines($session, [string[]]$lines) {
    $client = Open-SessionPipe $session 10000
    if (-not $client) {
        Write-Host "cannot reach the app on \\.\pipe\$($session.pipe)."
        return [pscustomobject]@{ Replies = @(); NotOk = -1 }
    }
    $utf8 = New-Object System.Text.UTF8Encoding($false)
    $writer = New-Object System.IO.StreamWriter($client, $utf8)
    $writer.AutoFlush = $true
    $reader = New-Object System.IO.StreamReader($client, $utf8)
    $replies = New-Object System.Collections.ArrayList
    $notOk = 0
    try {
        foreach ($line in $lines) {
            $writer.WriteLine($line)
            $reply = $reader.ReadLine()
            if ($null -eq $reply) {
                Write-Host "the app stopped replying."
                $notOk = -1
                break
            }
            $null = $replies.Add($reply)
            if ($reply -notmatch '"ok":\s*true') { $notOk++ }
        }
    } catch {
        Write-Host "the app stopped replying: $($_.Exception.Message)"
        $notOk = -1
    } finally {
        $writer.Dispose()
        $reader.Dispose()
        $client.Dispose()
    }
    return [pscustomobject]@{ Replies = $replies.ToArray(); NotOk = $notOk }
}

# A hidden PowerShell that outlives this one and ends the session's app once
# `seconds` pass, so a session nobody stops does not keep the app, and its
# exe, around. It acts only on the app it was started for, and takes the
# session file only if it is still that session's.
function Start-Watchdog($session, [int]$seconds) {
    $body = @'
Start-Sleep -Seconds __SECONDS__
$p = Get-Process -Id __PID__ -ErrorAction SilentlyContinue
if ($p -and $p.ProcessName -eq 'boundless' -and
    [Math]::Abs(($p.StartTime - [DateTime]::Parse('__STARTED__')).TotalSeconds) -lt 2) {
    Stop-Process -Id $p.Id -Force
    if (Test-Path -LiteralPath '__STATE__') {
        $s = Get-Content -Raw -Encoding UTF8 -LiteralPath '__STATE__' | ConvertFrom-Json
        if ($s -and $s.pid -eq __PID__ -and $s.started -eq '__STARTED__') {
            Remove-Item -LiteralPath '__STATE__' -ErrorAction SilentlyContinue
        }
    }
}
'@
    $body = $body.Replace("__SECONDS__", "$seconds").Replace("__PID__", "$($session.pid)")
    $body = $body.Replace("__STARTED__", $session.started).Replace("__STATE__", $statePath)
    $shell = (Get-Process -Id $PID).Path
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($body))
    Start-Process -FilePath $shell `
        -ArgumentList "-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand $encoded" `
        -WindowStyle Hidden -PassThru
}

function Stop-Watchdog($session) {
    $watchdog = Get-RecordedProcess $session.watchdog $session.watchdogStarted "powershell"
    if ($watchdog) { Stop-Process -Id $watchdog.Id -Force }
}

function Start-Session {
    $old = Read-Session
    if ($old) {
        if (Get-RecordedProcess $old.pid $old.started "boundless") {
            Write-Host "a session is already running (pid $($old.pid), started $($old.started)); stop it first."
            exit 2
        }
        # Its app is gone: forget it, and its watch.
        Stop-Watchdog $old
        Remove-Item -LiteralPath $statePath
    }
    if ($MaxMinutes -lt 1) {
        Write-Host "-MaxMinutes must be at least 1."
        exit 2
    }
    if (-not $Scratch) { $Scratch = Get-DriverScratchPath "pipe" }
    Initialize-DriverScratch $Scratch
    $exe = Initialize-DriverBuild

    # Hidden, on a pipe named for this session, in the scratch folder.
    $name = "boundless-driver-" + [guid]::NewGuid().ToString("N").Substring(0, 8)
    $env:BOUNDLESS_DRIVER_HIDDEN = "1"
    $env:GPUI_KIT_DRIVER = "socket:$name"
    $env:BOUNDLESS_HOME = $Scratch
    $out = Join-Path $Scratch "driver-out.log"
    $err = Join-Path $Scratch "driver-err.log"
    $app = Start-Process -FilePath $exe `
        -RedirectStandardOutput $out -RedirectStandardError $err -WindowStyle Hidden -PassThru
    $null = $app.Handle
    $session = [pscustomobject]@{
        pid = $app.Id
        started = $app.StartTime.ToString("o")
        pipe = $name
        scratch = $Scratch
        watchdog = 0
        watchdogStarted = ""
        maxMinutes = $MaxMinutes
    }

    # The driver starts with the first window; wait for its pipe to answer.
    $deadline = (Get-Date).AddSeconds(60)
    $up = $false
    while ($true) {
        if ($app.HasExited -or (Get-Date) -gt $deadline) {
            if (-not $app.HasExited) { Stop-Process -Id $app.Id -Force }
            Get-Content -LiteralPath $err -ErrorAction SilentlyContinue |
                Select-Object -First 20 | ForEach-Object { Write-Host "  $_" }
            Write-Host "the app's driver did not come up; nothing is left running."
            exit 2
        }
        $client = Open-SessionPipe $session 1000
        if ($client) {
            $client.Dispose()
            $up = $true
            break
        }
    }

    $watchdog = Start-Watchdog $session ($MaxMinutes * 60)
    $session.watchdog = $watchdog.Id
    $session.watchdogStarted = $watchdog.StartTime.ToString("o")
    $session | ConvertTo-Json | Set-Content -Encoding UTF8 -LiteralPath $statePath
    Write-Host "session pid $($session.pid) on \\.\pipe\$name, for up to $MaxMinutes min; scratch: $Scratch"
    Send-SessionLines $session @("windows") | Select-Object -ExpandProperty Replies | Write-Output
}

function Send-SessionCommands {
    $session = Read-Session
    if (-not $session) {
        Write-Host "no session; run: pipe.ps1 start"
        exit 2
    }
    if (-not (Get-RecordedProcess $session.pid $session.started "boundless")) {
        Stop-Watchdog $session
        Remove-Item -LiteralPath $statePath
        Write-Host "the session's app is gone; run: pipe.ps1 start"
        exit 1
    }
    $lines = @($Commands)
    if ($Script) {
        $path = if (Test-Path -LiteralPath $Script) {
            (Resolve-Path -LiteralPath $Script).Path
        } else {
            Join-Path (Get-Location).Path $Script
        }
        if (-not (Test-Path -LiteralPath $path)) {
            Write-Host "no script at $path"
            exit 2
        }
        $lines += Get-Content -Encoding UTF8 -LiteralPath $path
    }
    $lines = @($lines | Where-Object { $_ -notmatch '^\s*(#|$)' } | ForEach-Object { $_.Trim() })
    if ($lines.Count -eq 0) {
        Write-Host "nothing to send."
        exit 2
    }
    $result = Send-SessionLines $session $lines
    $result.Replies | Write-Output
    if ($result.NotOk -eq -1) {
        Write-Host "the session is lost; run: pipe.ps1 stop, then start."
        exit 1
    }
    if ($result.NotOk -gt 0) {
        Write-Host "$($result.NotOk) of $($lines.Count) commands not ok."
        exit 1
    }
}

function Show-Session {
    $session = Read-Session
    if (-not $session) {
        Write-Host "no session."
        exit 0
    }
    if (-not (Get-RecordedProcess $session.pid $session.started "boundless")) {
        Write-Host "the recorded session's app is gone (pid $($session.pid)); run: pipe.ps1 stop"
        exit 1
    }
    $minutes = [int]((Get-Date) - [DateTime]::Parse($session.started)).TotalMinutes
    Write-Host "running: pid $($session.pid), $minutes of up to $($session.maxMinutes) min; scratch: $($session.scratch)"
}

function Stop-Session {
    $session = Read-Session
    if (-not $session) {
        Write-Host "no session."
        exit 0
    }
    $app = Get-RecordedProcess $session.pid $session.started "boundless"
    if ($app) {
        $null = Send-SessionLines $session @("quit")
        if ($app.WaitForExit(10000)) {
            $app.Refresh()
            $code = $app.ExitCode
        } else {
            Stop-Process -Id $app.Id -Force
            $code = 124
            Write-Host "the app did not quit on its own and was stopped."
        }
    } else {
        $code = 1
        Write-Host "the session's app was already gone."
    }
    Stop-Watchdog $session
    Remove-Item -LiteralPath $statePath
    Write-Host "session ended (exit code $code); scratch: $($session.scratch)"
    exit $code
}

# Replies carry the UI's labels, Chinese among them: write them as UTF-8
# whatever the console's code page, and put that back afterwards.
$consoleEncoding = [Console]::OutputEncoding
try {
    try { [Console]::OutputEncoding = [Text.Encoding]::UTF8 } catch { }
    switch ($Action) {
        "start" { Start-Session }
        "send" { Send-SessionCommands }
        "status" { Show-Session }
        "stop" { Stop-Session }
    }
} finally {
    try { [Console]::OutputEncoding = $consoleEncoding } catch { }
}
