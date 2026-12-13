param([Parameter(Mandatory)][string]$OutputPath)
$ErrorActionPreference = 'Stop'
$metadataText = cargo metadata --locked --offline --format-version 1 --filter-platform x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { throw 'Cannot enumerate Cargo dependency notices.' }
$metadata = $metadataText | ConvertFrom-Json
$content = New-Object Text.StringBuilder
[void]$content.AppendLine('Guide Bot third-party Rust dependency notices')
foreach ($package in ($metadata.packages | Sort-Object name, version)) {
    if (!$package.source) { continue }
    $root = [IO.Path]::GetFullPath([IO.Path]::GetDirectoryName($package.manifest_path))
    [void]$content.AppendLine("`r`n$($package.name) $($package.version) - $($package.license)")
    $files = @(Get-ChildItem -LiteralPath $root -File | Where-Object { $_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE|PATENTS)([._-].*|$)' })
    if ($package.license_file) {
        $license = [IO.Path]::GetFullPath($(if ([IO.Path]::IsPathRooted($package.license_file)) { $package.license_file } else { Join-Path $root $package.license_file }))
        if (!$license.StartsWith($root.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'A dependency license path escapes its package directory.' }
        $files += Get-Item -LiteralPath $license
    }
    foreach ($file in ($files | Sort-Object FullName -Unique)) {
        if ($file.Length -gt 1MB) { throw 'Unexpectedly large dependency notice.' }
        [void]$content.AppendLine($file.Name)
        [void]$content.AppendLine((Get-Content -LiteralPath $file.FullName -Raw -Encoding UTF8))
    }
}
Set-Content -LiteralPath $OutputPath -Value $content.ToString() -Encoding UTF8
