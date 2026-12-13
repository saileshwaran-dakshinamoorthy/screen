param([ValidateRange(10, 120)][int]$Seconds = 30)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path "$PSScriptRoot\..").Path
foreach ($executable in @("$project\target\release\remote-host.exe", "$project\target\release\remote-viewer.exe")) { if (!(& $executable --build-info | ConvertFrom-Json).developmentPairing) { throw 'Build both apps with the development-pairing feature to use disposable test credentials.' } }
$fixture = "$project\target\business-fixture.json"
$stopFile = "$project\target\business-fixture.stop"
if ((Test-Path -LiteralPath $fixture) -or (Test-Path -LiteralPath $stopFile)) { throw 'Stale business fixture files exist. Check that the previous fixture has stopped first.' }
$logs = Join-Path "$project\target" ('business-pair-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $logs | Out-Null
$api = $null; $hostProcess = $null; $viewerProcess = $null
$oldEmail = $env:GUIDE_BOT_EMAIL; $oldPassword = $env:GUIDE_BOT_PASSWORD
try {
    $api = Start-Process -FilePath 'node' -ArgumentList @('apps/api/test/desktop-fixture.js') -WorkingDirectory $project -WindowStyle Hidden -PassThru -RedirectStandardOutput "$logs\api.log" -RedirectStandardError "$logs\api.err"
    $deadline = [DateTime]::UtcNow.AddSeconds(45)
    while (!(Test-Path -LiteralPath $fixture)) {
        if ($api.HasExited -or [DateTime]::UtcNow -ge $deadline) { throw "Business fixture startup failed; see $logs\api.err" }
        Start-Sleep -Milliseconds 100
    }
    $data = Get-Content -LiteralPath $fixture -Raw | ConvertFrom-Json
    $env:GUIDE_BOT_EMAIL = 'viewer@desktop.test'; $env:GUIDE_BOT_PASSWORD = $data.password
    $viewerProcess = Start-Process -FilePath "$project\target\release\remote-viewer.exe" -ArgumentList @('--business', $data.origin, '--local', '127.0.0.1', '--seconds', "$Seconds", '--no-audio', '--test-credentials') -WindowStyle Hidden -PassThru -RedirectStandardOutput "$logs\viewer.log" -RedirectStandardError "$logs\viewer.err"
    Start-Sleep -Seconds 2
    $env:GUIDE_BOT_EMAIL = 'host@desktop.test'
    $hostProcess = Start-Process -FilePath "$project\target\release\remote-host.exe" -ArgumentList @('--business', $data.origin, '--local', '127.0.0.1', '--viewer-id', $data.viewerId, '--seconds', "$Seconds", '--no-audio', '--test-credentials') -WindowStyle Hidden -PassThru -RedirectStandardOutput "$logs\host.log" -RedirectStandardError "$logs\host.err"
    $env:GUIDE_BOT_EMAIL = $oldEmail; $env:GUIDE_BOT_PASSWORD = $oldPassword
    Write-Output 'Approve the business Viewer test manually. Choose No for view-only control. Audio is disabled.'
    if (!$viewerProcess.WaitForExit(($Seconds + 210) * 1000)) { throw 'Business viewer timed out.' }
    if (!$hostProcess.WaitForExit(20000)) { throw 'Business host did not stop after disconnect.' }
    if ($viewerProcess.ExitCode -ne 0 -or $hostProcess.ExitCode -ne 0) { throw "Business media test failed; see $logs" }
    $result = Get-Content -LiteralPath "$logs\viewer.log" -Raw
    if ($result -notmatch 'Presented ([1-9][0-9]*) video frames') { throw 'Business viewer presented no frames.' }
    Write-Output "Business pair passed: $($Matches[1]) frames. Logs: $logs"
} finally {
    $env:GUIDE_BOT_EMAIL = $oldEmail; $env:GUIDE_BOT_PASSWORD = $oldPassword
    foreach ($child in @($viewerProcess, $hostProcess)) { if ($null -ne $child -and !$child.HasExited) { $child.Kill(); $child.WaitForExit() } }
    if ($null -ne $api -and !$api.HasExited) {
        Set-Content -LiteralPath $stopFile -Value 'stop'
        if (!$api.WaitForExit(20000)) { Write-Warning 'The disposable API is still shutting down; its watchdog also stops it after five minutes.' }
    }
    if ($null -ne $api -and $api.HasExited) {
        if (Test-Path -LiteralPath $fixture) { Remove-Item -LiteralPath $fixture }
        if (Test-Path -LiteralPath $stopFile) { Remove-Item -LiteralPath $stopFile }
    }
}
