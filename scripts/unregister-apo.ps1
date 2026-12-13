<#
.SYNOPSIS
    Undoes scripts\register-apo.ps1: restores the endpoint values, removes our registrations
    and the installed DLL. Run from an elevated PowerShell.

.DESCRIPTION
    Uses the newest backup under %ProgramData%\system-audio-fx\backup (or -BackupDir) to put
    every endpoint value back exactly as it was. Without a backup, -EndpointId removes only
    the slot values (EFX/SFX/MFX) that point at our APO.
    The Windows Audio service is stopped meanwhile and always started again.

.PARAMETER BackupDir
    A specific backup folder. Default: the newest one.

.PARAMETER EndpointId
    Only needed when there is no backup folder.

.PARAMETER DryRun
    Only prints what would happen.
#>
[CmdletBinding()]
param(
    [string]$BackupDir,
    [string]$EndpointId,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'apo-common.ps1')

if (-not [Environment]::Is64BitProcess) { throw 'Use 64-bit PowerShell.' }
if (-not $DryRun -and -not (Test-IsAdmin)) { throw 'Run this script as administrator (or add -DryRun).' }

$backup = $null
if (-not $BackupDir -and (Test-Path -LiteralPath $script:BackupRoot)) {
    # Only folders written by register-apo.ps1 (the one-off eapo-sfx-* backups have no backup.json).
    $newest = Get-ChildItem -LiteralPath $script:BackupRoot -Directory |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'backup.json') } |
        Sort-Object Name | Select-Object -Last 1
    if ($newest) { $BackupDir = $newest.FullName }
}
if ($BackupDir) {
    $file = Join-Path $BackupDir 'backup.json'
    if (-not (Test-Path -LiteralPath $file)) { throw "No backup.json in $BackupDir" }
    $backup = Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
    $endpoint = $backup.endpoint
    Write-Host "Using backup: $BackupDir"
} elseif ($EndpointId) {
    $endpoint = Get-EndpointPath $EndpointId
    Write-Host 'No backup found: only the slot values that point at our APO will be removed.'
} else {
    throw 'No backup folder found. Pass -EndpointId to remove our entry without a backup.'
}

$fxKey = Join-Path $endpoint 'FxProperties'
Write-Host "Endpoint: $endpoint"
Write-Host 'Will: restore endpoint values, remove COM + APO registrations, delete the installed DLL, restart the audio service.'
if ($DryRun) { Write-Host '[dry-run] nothing was changed.'; return }

try {
    Stop-AudioService
    if (Test-Path -LiteralPath $fxKey) {
        if ($backup) {
            foreach ($record in $backup.values) { Restore-ValueRecord $fxKey $record }
        } else {
            # Without a backup a replaced Microsoft value cannot be restored; warn instead of guessing.
            foreach ($slot in $script:Slots.Keys) {
                $current = Get-ValueRecord $fxKey $script:Slots[$slot].Clsid
                if ($current.existed -and $current.value -eq $script:ApoClsid) {
                    Remove-RegistryValue $fxKey $script:Slots[$slot].Clsid
                    if ($slot -ne 'Efx') { Write-Warning "The $slot slot is now empty and its original APO could not be restored (no backup)." }
                }
            }
        }
    } else {
        Write-Warning "The endpoint no longer exists: $fxKey (nothing to restore there)."
    }
    Remove-ApoRegistration
    Remove-InstalledDll
    Write-Host 'Removed.'
}
finally {
    Start-AudioService
}
