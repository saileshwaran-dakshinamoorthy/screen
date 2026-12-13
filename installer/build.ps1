param(
    [string]$Wix = "$PSScriptRoot\..\.tools\wix5\wix.exe",
    [string]$CertificateThumbprint,
    [string]$SignTool,
    [version]$Version = '0.1.0',
    [uri]$TimestampUrl
)
$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path "$PSScriptRoot\..").Path
$previousRustFlags = $env:RUSTFLAGS
$previousEncodedRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
if ($Version.Major -gt 255 -or $Version.Minor -gt 255 -or $Version.Build -lt 0 -or $Version.Build -gt 65535 -or $Version.Revision -ge 0) { throw 'MSI version must use three components: major <=255, minor <=255, build <=65535.' }
$msiVersion = $Version.ToString(3)
$package = "$projectRoot\dist\GuideBot-$msiVersion-x64.msi"
if ($TimestampUrl -and $TimestampUrl.Scheme -ne 'https') { throw 'Use an HTTPS RFC 3161 timestamp URL.' }
function Sign-Artifact([string]$Path) {
    $arguments = @('sign', '/sha1', $CertificateThumbprint, '/fd', 'SHA256')
    if ($TimestampUrl) { $arguments += @('/tr', $TimestampUrl.AbsoluteUri, '/td', 'SHA256') }
    & $SignTool @arguments $Path
    if ($LASTEXITCODE -ne 0) { throw "Signing failed: $Path" }
}
Push-Location $projectRoot
try {
    if ($previousEncodedRustFlags) { $env:CARGO_ENCODED_RUSTFLAGS = $previousEncodedRustFlags + [char]31 + '-C' + [char]31 + 'target-feature=+crt-static' }
    else { $env:RUSTFLAGS = ($previousRustFlags + ' -C target-feature=+crt-static').Trim() }
    if (Test-Path "$projectRoot\.tools\cmake-3.31.10-windows-x86_64\bin\cmake.exe") {
        $env:CMAKE = "$projectRoot\.tools\cmake-3.31.10-windows-x86_64\bin\cmake.exe"
    }
    cargo build --release --locked -p remote-host-service -p remote-host -p remote-viewer
    if ($LASTEXITCODE -ne 0) { throw 'Rust release build failed.' }
    & "$projectRoot\crates\encode\native\build.ps1"
    if ($LASTEXITCODE -ne 0) { throw "Software codec build failed." }
    $software = Get-Content "$projectRoot\target\release\software-codec.json" -Raw | ConvertFrom-Json
    & "$projectRoot\crates\audio\native\build.ps1"
    if (!(Test-Path "$projectRoot\target\release\guide_aec.dll")) { throw 'AEC3 runtime is required for packaging.' }
    & "$PSScriptRoot\collect-notices.ps1" -OutputPath "$projectRoot\target\release\licenses\Rust-Notices.txt"
    if ($CertificateThumbprint) {
        if (!$SignTool) { throw 'Pass SignTool when a signing thumbprint is provided.' }
        foreach ($binary in @('remote-host-service.exe', 'remote-host.exe', 'remote-viewer.exe', 'guide_aec.dll', 'guide_x264.dll', $software.codec, $software.utility, $software.resample)) {
            Sign-Artifact "$projectRoot\target\release\$binary"
        }
    }
    New-Item -ItemType Directory -Force "$projectRoot\dist" | Out-Null
    & $Wix build "$PSScriptRoot\GuideBot.wxs" -arch x64 -d "BinDir=$projectRoot\target\release" -d "InstallerDir=$PSScriptRoot" -d "ProductVersion=$msiVersion" -d "CodecName=$($software.codec)" -d "UtilityName=$($software.utility)" -d "ResampleName=$($software.resample)" -o $package
    if ($LASTEXITCODE -ne 0) { throw 'WiX build failed.' }
    if ($CertificateThumbprint) {
        Sign-Artifact $package
    }
} finally {
    $env:RUSTFLAGS = $previousRustFlags
    $env:CARGO_ENCODED_RUSTFLAGS = $previousEncodedRustFlags
    Pop-Location
}
