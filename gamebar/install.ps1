# Installs the DualSound Xbox Game Bar widget. Run from the folder holding
# DualSound-Widget.msix and DualSound-Widget.cer; asks for administrator rights.
#
# It (1) trusts the widget's signing certificate for app packages (Local Machine >
# Trusted People), (2) installs the package and (3) lets the widget reach the DualSense
# Audio app on 127.0.0.1 (Windows blocks loopback for Store-style apps by default).
# Run with -Uninstall to remove the widget and its loopback exemption.
param([switch]$Uninstall)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) {
    $argsList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', "`"$($MyInvocation.MyCommand.Path)`"")
    if ($Uninstall) { $argsList += '-Uninstall' }
    Start-Process powershell.exe -Verb RunAs -ArgumentList $argsList -Wait
    return
}

$name = 'Northvector.DualSound'
if ($Uninstall) {
    $pkg = Get-AppxPackage $name
    if ($pkg) {
        CheckNetIsolation.exe LoopbackExempt -d "-n=$($pkg.PackageFamilyName)" | Out-Null
        Remove-AppxPackage $pkg.PackageFullName
    }
    Write-Host 'DualSound widget removed.'
    Read-Host 'Press Enter to close'
    return
}

$cer = Join-Path $here 'DualSound-Widget.cer'
$msix = Join-Path $here 'DualSound-Widget.msix'
Import-Certificate -FilePath $cer -CertStoreLocation 'Cert:\LocalMachine\TrustedPeople' | Out-Null
Add-AppxPackage -Path $msix -ForceUpdateFromAnyVersion
$pkg = Get-AppxPackage $name
CheckNetIsolation.exe LoopbackExempt -a "-n=$($pkg.PackageFamilyName)" | Out-Null

Write-Host "Installed $($pkg.Name) $($pkg.Version)."
Write-Host 'Open Xbox Game Bar (Win+G) > Widget menu > DualSound.'
Read-Host 'Press Enter to close'
