[CmdletBinding(SupportsShouldProcess, DefaultParameterSetName = 'Enable')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Enable')][uri]$FeedUri,
    [Parameter(Mandatory, ParameterSetName = 'Enable')][ValidatePattern('^[A-Fa-f0-9]{40}$')][string]$PublisherThumbprint,
    [Parameter(Mandatory, ParameterSetName = 'Disable')][switch]$Disable
)
$ErrorActionPreference = 'Stop'
$registry = 'HKLM:\SOFTWARE\Guide Bot'
$taskName = 'GuideBotUpdate'
if (!$Disable -and (!$FeedUri.IsAbsoluteUri -or $FeedUri.Scheme -ne 'https' -or $FeedUri.UserInfo -or $FeedUri.Fragment)) { throw 'Use an absolute HTTPS update feed URL without credentials or a fragment.' }
if (!$PSCmdlet.ShouldProcess('Guide Bot machine update settings and scheduled task', $(if ($Disable) { 'Disable automatic updates' } else { 'Check signed updates every six hours while the apps are closed' }))) { return }
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (!$principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run this installed configuration tool from an administrator PowerShell.' }
if ($Disable) {
    $task = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if ($task) { Unregister-ScheduledTask -TaskName $taskName -Confirm:$false }
    if (Test-Path -LiteralPath $registry) { Remove-ItemProperty -LiteralPath $registry -Name UpdateFeed, PublisherThumbprint -ErrorAction SilentlyContinue }
    return
}
$installed = Get-ItemProperty -LiteralPath $registry
$installDirectory = (Resolve-Path -LiteralPath $installed.InstallDir).Path.TrimEnd('\')
if ($installDirectory -ne (Resolve-Path -LiteralPath $PSScriptRoot).Path.TrimEnd('\')) { throw 'Run the configuration tool from the MSI installation directory.' }
$updater = Join-Path $installDirectory 'update.ps1'
if (!(Test-Path -LiteralPath $updater)) { throw 'The installed updater is missing.' }
$acl = New-Object Security.AccessControl.RegistrySecurity
$acl.SetAccessRuleProtection($true, $false)
foreach ($entry in @(@('S-1-5-18', 'FullControl'), @('S-1-5-32-544', 'FullControl'), @('S-1-5-32-545', 'ReadKey'))) {
    $sid = New-Object Security.Principal.SecurityIdentifier($entry[0])
    $rule = New-Object Security.AccessControl.RegistryAccessRule($sid, [Microsoft.Win32.RegistryRights]$entry[1], [Security.AccessControl.InheritanceFlags]::ContainerInherit, [Security.AccessControl.PropagationFlags]::None, [Security.AccessControl.AccessControlType]::Allow)
    $acl.AddAccessRule($rule)
}
Set-Acl -LiteralPath $registry -AclObject $acl
New-ItemProperty -LiteralPath $registry -Name UpdateFeed -Value $FeedUri.AbsoluteUri -PropertyType String -Force | Out-Null
New-ItemProperty -LiteralPath $registry -Name PublisherThumbprint -Value $PublisherThumbprint.ToUpperInvariant() -PropertyType String -Force | Out-Null
$powershell = "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
$action = New-ScheduledTaskAction -Execute $powershell -Argument ('-NoProfile -NonInteractive -ExecutionPolicy Bypass -File "' + $updater + '" -FromRegistry')
$trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Hours 6)
$taskPrincipal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit (New-TimeSpan -Minutes 20)
Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Principal $taskPrincipal -Settings $settings -Description 'Install a newer Guide Bot MSI only after SHA-256 and publisher signature verification; defer while desktop apps are open.' -Force | Out-Null
Write-Output 'Guide Bot automatic updates configured. Run configure-update.ps1 -Disable before uninstalling.'
