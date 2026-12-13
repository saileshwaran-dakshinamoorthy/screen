param([ValidateRange(10, 300)][int]$Seconds = 30)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path "$PSScriptRoot\..").Path
$hostExe = "$project\target\release\remote-host.exe"
$viewerExe = "$project\target\release\remote-viewer.exe"
if (!(Test-Path $hostExe) -or !(Test-Path $viewerExe)) { throw 'Build the release desktop applications first.' }
foreach ($executable in @($hostExe, $viewerExe)) { if (!(& $executable --build-info | ConvertFrom-Json).developmentPairing) { throw 'Build both apps with the development-pairing feature before running this diagnostic.' } }
$logs = Join-Path "$project\target" ('local-pair-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $logs | Out-Null
$hostProcess = $null
$viewerProcess = $null
$previousKey = $env:GUIDE_BOT_SESSION_KEY
try {
    $hostProcess = Start-Process -FilePath $hostExe -ArgumentList @('--serve', '127.0.0.1:19800', '--seconds', "$Seconds", '--no-audio') -WindowStyle Hidden -PassThru -RedirectStandardOutput "$logs\host.log" -RedirectStandardError "$logs\host.err"
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    do {
        if ($hostProcess.HasExited) { throw "Host startup failed; see $logs\host.err" }
        $output = Get-Content -LiteralPath "$logs\host.log" -Raw -ErrorAction SilentlyContinue
        $match = $null
        if ($output) { $match = [regex]::Match($output, 'One-time session key \(share privately\): ([a-f0-9]{64})') }
        if ($null -ne $match -and $match.Success) { break }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    if ($null -eq $match -or !$match.Success) { throw 'Host did not produce a session key before the startup deadline.' }
    $env:GUIDE_BOT_SESSION_KEY = $match.Groups[1].Value
    $viewerProcess = Start-Process -FilePath $viewerExe -ArgumentList @('--connect', '127.0.0.1:19800', '--seconds', "$Seconds", '--no-audio') -WindowStyle Hidden -PassThru -RedirectStandardOutput "$logs\viewer.log" -RedirectStandardError "$logs\viewer.err"
    $env:GUIDE_BOT_SESSION_KEY = $previousKey
    Write-Output 'Approve the Guide Bot screen-sharing dialog manually. Choose No at the control prompt for a view-only test. Audio is disabled for this same-computer test.'
    if (!$viewerProcess.WaitForExit(($Seconds + 120) * 1000)) { throw 'Local pair timed out waiting for approval or completion.' }
    if (!$hostProcess.WaitForExit(15000)) { throw 'Host did not stop after viewer disconnect.' }
    if ($viewerProcess.ExitCode -ne 0 -or $hostProcess.ExitCode -ne 0) { throw "Local pair failed; inspect the error logs in $logs" }
    $viewerOutput = Get-Content -LiteralPath "$logs\viewer.log" -Raw
    if ($viewerOutput -notmatch 'Presented ([1-9][0-9]*) video frames') { throw 'The viewer did not report presented frames.' }
    Write-Output "Local pair passed: $($Matches[1]) frames presented. Logs: $logs"
} finally {
    $env:GUIDE_BOT_SESSION_KEY = $previousKey
    foreach ($child in @($viewerProcess, $hostProcess)) {
        if ($null -ne $child -and !$child.HasExited) { $child.Kill(); $child.WaitForExit() }
    }
    # The key is short-lived and no longer needed after both processes stop.
    if (Test-Path -LiteralPath "$logs\host.log") {
        $redacted = (Get-Content -LiteralPath "$logs\host.log" -Raw) -replace 'One-time session key \(share privately\): [a-f0-9]{64}', 'One-time session key: [expired and redacted]'
        Set-Content -LiteralPath "$logs\host.log" -Value $redacted
    }
}
