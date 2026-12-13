param([string]$Source)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path "$PSScriptRoot\..\..\..").Path
if (!$Source) {
    $Source = (Get-ChildItem "$project\.tools\ffmpeg-gpl\unpacked" -Directory | Where-Object { Test-Path "$($_.FullName)\include\libavcodec\avcodec.h" } | Select-Object -First 1).FullName
}
if (!$Source) { throw 'Pass a verified FFmpeg shared GPL SDK directory containing bin and include.' }
$codec = Get-ChildItem "$Source\bin" -Filter 'avcodec-*.dll' | Select-Object -First 1
$utility = Get-ChildItem "$Source\bin" -Filter 'avutil-*.dll' | Select-Object -First 1
$resample = Get-ChildItem "$Source\bin" -Filter 'swresample-*.dll' | Select-Object -First 1
if (!$codec -or !$utility -or !$resample) { throw 'The FFmpeg shared runtime is incomplete.' }
$build = "$project\.tools\x264-shim"
$output = "$project\target\release"
New-Item -ItemType Directory -Force $build, $output, "$output\licenses" | Out-Null
$codecExports = @('avcodec_version','avcodec_find_encoder_by_name','avcodec_alloc_context3','avcodec_open2','avcodec_send_frame','avcodec_receive_packet','avcodec_free_context','av_packet_alloc','av_packet_free','av_packet_unref')
$utilityExports = @('avutil_version','av_frame_alloc','av_frame_free','av_frame_get_buffer','av_frame_make_writable','av_opt_set','av_log_set_level')
Set-Content -LiteralPath "$build\codec.def" -Value ((@("LIBRARY $($codec.Name)", 'EXPORTS') + $codecExports) -join "`r`n") -Encoding ASCII
Set-Content -LiteralPath "$build\utility.def" -Value ((@("LIBRARY $($utility.Name)", 'EXPORTS') + $utilityExports) -join "`r`n") -Encoding ASCII
$vswhere = [Environment]::GetFolderPath('ProgramFilesX86') + '\Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -latest -products '*' -property installationPath
if (!$vs) { throw 'Visual Studio C++ tools are required.' }
$command = 'call "' + $vs + '\VC\Auxiliary\Build\vcvars64.bat" && lib /nologo /MACHINE:X64 /DEF:"' + $build + '\codec.def" /OUT:"' + $build + '\codec.lib" && lib /nologo /MACHINE:X64 /DEF:"' + $build + '\utility.def" /OUT:"' + $build + '\utility.lib" && cl /nologo /LD /EHsc /std:c++20 /O2 /MT /I"' + $Source + '\include" "' + $PSScriptRoot + '\x264.cpp" /Fo"' + $build + '\x264.obj" /link /OUT:"' + $output + '\guide_x264.dll" /IMPLIB:"' + $build + '\guide_x264.lib" "' + $build + '\codec.lib" "' + $build + '\utility.lib"'
& $env:COMSPEC /d /s /c $command
if ($LASTEXITCODE -ne 0) { throw 'Software x264 shim compilation failed.' }
foreach ($library in @($codec, $utility, $resample)) { Copy-Item -LiteralPath $library.FullName -Destination $output }
Copy-Item -LiteralPath "$Source\LICENSE.txt" -Destination "$output\licenses\FFmpeg-GPL.txt"
Copy-Item -LiteralPath "$PSScriptRoot\README.md" -Destination "$output\licenses\Software-Codec-Sources.md"
$manifest = [ordered]@{ codec = $codec.Name; utility = $utility.Name; resample = $resample.Name }
$manifest | ConvertTo-Json | Set-Content -LiteralPath "$output\software-codec.json" -Encoding UTF8
Write-Output 'Software x264 runtime built with matching FFmpeg headers and shared libraries.'
