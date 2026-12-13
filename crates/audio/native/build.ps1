param([string]$Source)
$ErrorActionPreference = 'Stop'
$project = (Resolve-Path "$PSScriptRoot\..\..\..").Path
$python = "$project\.tools\python\python.exe"
if (!(Test-Path $python)) { throw 'Portable Python with Meson and Ninja is required in .tools/python.' }
if (!$Source) {
    $Source = (Get-ChildItem "$env:USERPROFILE\.cargo\registry\src" -Depth 1 -Directory -Filter 'webrtc-audio-processing-sys-2.1.0' | Select-Object -First 1).FullName
    if (!$Source) { throw 'Download webrtc-audio-processing-sys 2.1.0 with cargo info first, or pass -Source.' }
    $Source = Join-Path $Source 'webrtc-audio-processing'
}
$nativeSource = "$project\.tools\apm-source"
if (!(Test-Path "$nativeSource\meson.build")) {
    New-Item -ItemType Directory -Force $nativeSource | Out-Null
    Copy-Item -Path "$Source\*" -Destination $nativeSource -Recurse
}
$env:PATH = "$project\.tools\python\Scripts;$env:PATH"
$nativeBuild = "$project\.tools\apm-build"
if (!(Test-Path "$nativeBuild\build.ninja")) {
    & $python -m mesonbuild.mesonmain setup --vsenv --buildtype=release -Ddefault_library=static -Db_vscrt=mt -Dcpp_std=c++20 -Dabseil-cpp:cpp_std=c++20 $nativeBuild $nativeSource
    if ($LASTEXITCODE -ne 0) { throw 'WebRTC APM configuration failed.' }
}
& $python -m mesonbuild.mesonmain configure -Db_vscrt=mt -Dcpp_std=c++20 -Dabseil-cpp:cpp_std=c++20 $nativeBuild
if ($LASTEXITCODE -ne 0) { throw 'WebRTC APM language configuration failed.' }
& $python -m mesonbuild.mesonmain compile -C $nativeBuild -j 4
if ($LASTEXITCODE -ne 0) { throw 'WebRTC APM compilation failed.' }
$vswhere = [Environment]::GetFolderPath('ProgramFilesX86') + '\Microsoft Visual Studio\Installer\vswhere.exe'
$vs = & $vswhere -latest -products '*' -property installationPath
if (!$vs) { throw 'Visual Studio C++ tools are required.' }
$output = "$project\target\release"
New-Item -ItemType Directory -Force $output | Out-Null
$libraries = (Get-ChildItem $nativeBuild -Recurse -File -Filter '*.a' | ForEach-Object { '"' + $_.FullName + '"' }) -join ' '
$abseil = "$nativeSource\subprojects\abseil-cpp-20240722.0"
$command = 'call "' + $vs + '\VC\Auxiliary\Build\vcvars64.bat" && cl /nologo /LD /EHsc /std:c++20 /O2 /MT /DWEBRTC_WIN /DNOMINMAX /D_USE_MATH_DEFINES /I"' + $nativeSource + '\webrtc" /I"' + $abseil + '" "' + $PSScriptRoot + '\aec.cpp" /Fo"' + $nativeBuild + '\guide_aec.obj" /link /OUT:"' + $output + '\guide_aec.dll" /IMPLIB:"' + $nativeBuild + '\guide_aec.lib" ' + $libraries + ' winmm.lib ws2_32.lib advapi32.lib secur32.lib dbghelp.lib'
& $env:COMSPEC /d /s /c $command
if ($LASTEXITCODE -ne 0) { throw 'Guide Bot AEC shim link failed.' }
Write-Output "AEC3 shim built at $output\guide_aec.dll"
$licenses = "$output\licenses"
New-Item -ItemType Directory -Force $licenses | Out-Null
Copy-Item -LiteralPath "$nativeSource\COPYING" -Destination "$licenses\WebRTC-COPYING.txt"
Copy-Item -LiteralPath "$abseil\LICENSE" -Destination "$licenses\Abseil-LICENSE.txt"
$notices = @("WebRTC LICENSE", (Get-Content -LiteralPath "$nativeSource\webrtc\LICENSE" -Raw), "WebRTC PATENTS", (Get-Content -LiteralPath "$nativeSource\webrtc\PATENTS" -Raw))
foreach ($notice in (Get-ChildItem "$nativeSource\webrtc\third_party" -Recurse -File -Include 'LICENSE*','COPYING*')) {
    $notices += $notice.FullName.Substring($nativeSource.Length + 1)
    $notices += Get-Content -LiteralPath $notice.FullName -Raw
}
Set-Content -LiteralPath "$licenses\Native-Notices.txt" -Value ($notices -join "`r`n`r`n") -Encoding UTF8
