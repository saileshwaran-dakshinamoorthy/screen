[CmdletBinding(DefaultParameterSetName = 'Explicit')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Explicit')][uri]$FeedUri,
    [Parameter(Mandatory, ParameterSetName = 'Explicit')][ValidatePattern('^[A-Fa-f0-9]{40}$')][string]$PublisherThumbprint,
    [Parameter(Mandatory, ParameterSetName = 'Explicit')][version]$CurrentVersion,
    [Parameter(Mandatory, ParameterSetName = 'Installed')][switch]$FromRegistry
)
$ErrorActionPreference = 'Stop'
if ($FromRegistry) {
    $configuration = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Guide Bot'
    if (!$configuration.UpdateFeed -or !$configuration.PublisherThumbprint) { return }
    $FeedUri = [uri]$configuration.UpdateFeed
    $PublisherThumbprint = [string]$configuration.PublisherThumbprint
    $CurrentVersion = [version]$configuration.ProductVersion
    $installDirectory = (Resolve-Path -LiteralPath $configuration.InstallDir).Path.TrimEnd('\')
    if ($installDirectory -ne (Resolve-Path -LiteralPath $PSScriptRoot).Path.TrimEnd('\')) { throw 'Updater location differs from the administrator-owned installation record.' }
    $busy = Get-CimInstance Win32_Process -Filter "Name='remote-host.exe' OR Name='remote-viewer.exe'" | Where-Object {
        $_.ExecutablePath -and [IO.Path]::GetDirectoryName($_.ExecutablePath).TrimEnd('\') -eq $installDirectory -and $_.CommandLine -notmatch '^"[^"]+"\s+--service-helper\s*$'
    }
    if ($busy) { return }
}
if ($PublisherThumbprint -notmatch '^[A-Fa-f0-9]{40}$') { throw 'Invalid publisher thumbprint.' }
if (!$FeedUri.IsAbsoluteUri -or $FeedUri.Scheme -ne 'https' -or $FeedUri.UserInfo -or $FeedUri.Fragment) { throw 'The update feed must use HTTPS without credentials or a fragment.' }
function Read-UpdateResource([uri]$Uri, [long]$Limit, [int]$Seconds, [string]$Destination) {
    Add-Type -AssemblyName System.Net.Http
    $handler = New-Object Net.Http.HttpClientHandler
    $handler.AllowAutoRedirect = $false
    $client = New-Object Net.Http.HttpClient($handler)
    $client.Timeout = [TimeSpan]::FromSeconds($Seconds)
    $cancellation = New-Object Threading.CancellationTokenSource
    $cancellation.CancelAfter([TimeSpan]::FromSeconds($Seconds))
    $response = $null; $stream = $null; $output = $null
    try {
        $response = $client.GetAsync($Uri, [Net.Http.HttpCompletionOption]::ResponseHeadersRead, $cancellation.Token).GetAwaiter().GetResult()
        if (!$response.IsSuccessStatusCode) { throw "Update server returned HTTP $([int]$response.StatusCode). Redirects are refused." }
        if ($response.Content.Headers.ContentLength -gt $Limit) { throw 'Update resource exceeds its size limit.' }
        $stream = $response.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
        if ($stream.CanTimeout) { $stream.ReadTimeout = 5000 }
        if ($Destination) { $output = [IO.File]::Open($Destination, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None) }
        else { $output = New-Object IO.MemoryStream }
        $buffer = New-Object byte[] 65536
        $total = 0L
        while ($true) {
            $count = $stream.ReadAsync($buffer, 0, $buffer.Length, $cancellation.Token).GetAwaiter().GetResult()
            if ($count -eq 0) { break }
            $total += $count
            if ($total -gt $Limit) { throw 'Update resource exceeds its size limit.' }
            $output.Write($buffer, 0, $count)
        }
        if (!$Destination) { return [Text.Encoding]::UTF8.GetString($output.ToArray()) }
    } finally {
        if ($output) { $output.Dispose() }; if ($stream) { $stream.Dispose() }; if ($response) { $response.Dispose() }
        $cancellation.Dispose(); $client.Dispose(); $handler.Dispose()
    }
}
$feed = Read-UpdateResource -Uri $FeedUri -Limit 32768 -Seconds 30 | ConvertFrom-Json
if ([string]$feed.version -notmatch '^\d{1,3}\.\d{1,3}\.\d{1,5}$') { throw 'Invalid update version.' }
if ([version]$feed.version -le $CurrentVersion) { return }
$packageUri = [uri]$feed.url
if (!$packageUri.IsAbsoluteUri -or $packageUri.Scheme -ne 'https' -or $packageUri.Authority -ne $FeedUri.Authority -or $packageUri.UserInfo -or $packageUri.Fragment) {
    throw 'The MSI must use HTTPS on the update feed host.'
}
if ([string]$feed.sha256 -notmatch '^[A-Fa-f0-9]{64}$') { throw 'Invalid package SHA-256.' }
$downloadDirectory = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $downloadDirectory | Out-Null
$package = Join-Path $downloadDirectory 'GuideBot.msi'
$lockedPackage = $null
try {
    # Restrict the download directory before writing executable content.
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($sid in @([Security.Principal.WindowsIdentity]::GetCurrent().User, (New-Object Security.Principal.SecurityIdentifier('S-1-5-18')), (New-Object Security.Principal.SecurityIdentifier('S-1-5-32-544')))) {
        $rule = New-Object Security.AccessControl.FileSystemAccessRule($sid, [Security.AccessControl.FileSystemRights]::FullControl, [Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit', [Security.AccessControl.PropagationFlags]::None, [Security.AccessControl.AccessControlType]::Allow)
        $acl.AddAccessRule($rule)
    }
    Set-Acl -LiteralPath $downloadDirectory -AclObject $acl
    Read-UpdateResource -Uri $packageUri -Destination $package -Limit 536870912 -Seconds 300
    # Prevent replacement or modification between verification and MSI opening.
    $lockedPackage = [IO.File]::Open($package, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    if ((Get-FileHash -LiteralPath $package -Algorithm SHA256).Hash -ne $feed.sha256) {
        throw 'Downloaded MSI digest does not match the feed.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $package
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Thumbprint -ne $PublisherThumbprint) {
        throw 'MSI signature is invalid or signed by an unexpected publisher.'
    }
    . "$PSScriptRoot\msi-identity.ps1"
    $identity = Read-GuideBotMsiIdentity -Path $package
    if ($identity.ProductName -ne 'Guide Bot' -or [guid]$identity.UpgradeCode -ne [guid]'AB909AA4-BA81-49B3-A188-4149D7B8623F' -or [version]$identity.ProductVersion -ne [version]$feed.version) {
        throw 'The signed MSI product identity or version does not match the Guide Bot update feed.'
    }
    # Configure the scheduled task only with administrator-owned update settings.
    $process = Start-Process -FilePath "$env:WINDIR\System32\msiexec.exe" -ArgumentList @('/i', ('"' + $package + '"'), '/qn', '/norestart') -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -notin @(0, 3010)) { throw "MSI update failed with exit code $($process.ExitCode)." }
} finally {
    if ($lockedPackage) { $lockedPackage.Dispose() }
    # Remove only the exact paths created by this invocation.
    if (Test-Path -LiteralPath $package) { Remove-Item -LiteralPath $package -Force }
    if (Test-Path -LiteralPath $downloadDirectory) { Remove-Item -LiteralPath $downloadDirectory }
}
