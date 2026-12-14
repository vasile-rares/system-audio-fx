<#
.SYNOPSIS
    M2 spike: registers sfx_apo.dll as an effect APO (EFX, SFX or MFX slot) of ONE endpoint.

.DESCRIPTION
    Run from an elevated PowerShell (Run as administrator). What it does, in order:
      1. checks everything (admin rights, DLL, endpoint is active, the slot is free or
         -ReplaceExisting was given);
      2. writes a backup of the endpoint to %ProgramData%\system-audio-fx\backup\... ;
      3. stops the Windows Audio service, copies the DLL to C:\Program Files\system-audio-fx\,
         writes the COM and APO registrations and the two endpoint values;
      4. starts the Windows Audio service again (always, even if a step failed).
    If a step fails after the backup, the endpoint values are rolled back automatically.
    To remove everything later: scripts\unregister-apo.ps1

    Since M3 the APO applies the chain in %ProgramData%\system-audio-fx\config\config.json
    (same format as sfx-wav-cli --config) and follows edits to it within about half a second.
    Without that file the sound passes unchanged. The script creates the folder, not the file.

.PARAMETER EndpointId
    GUID of the render endpoint, from HKLM\...\MMDevices\Audio\Render. The script prints the
    device name and asks for confirmation before changing anything.

.PARAMETER Slot
    Efx (default), Sfx or Mfx. Equalizer APO runs in Sfx + Mfx on this PC; Efx is not used by
    anything here. Mfx is the post-mix slot of the DEFAULT processing mode.

.PARAMETER ReplaceExisting
    Needed when the slot already holds another APO (usually a Microsoft one). The original value
    is saved in the backup and put back by unregister-apo.ps1.

.PARAMETER Dll
    The built DLL. Default: target\debug\sfx_apo.dll in this repository. Use
    target\release\sfx_apo.dll (cargo build -p sfx-apo --release) to measure the CPU cost.

.PARAMETER InstallInSystem32
    Put the DLL in C:\Windows\System32 instead of Program Files. Diagnostic switch: the first
    trace showed audiodg searching for the bare file name along the system search path.
    The undo script removes it from there too.

.PARAMETER DryRun
    Only checks and prints what would happen. Works without administrator rights.

.PARAMETER Yes
    Skip the confirmation question.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$EndpointId,
    [ValidateSet('Efx', 'Sfx', 'Mfx')][string]$Slot = 'Efx',
    [switch]$ReplaceExisting,
    [string]$Dll,
    [switch]$InstallInSystem32,
    [switch]$DryRun,
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'apo-common.ps1')
if (-not $Dll) { $Dll = Join-Path $PSScriptRoot '..\target\debug\sfx_apo.dll' }

# ---- 1. checks (nothing is changed here) -------------------------------------------------
if (-not [Environment]::Is64BitProcess) { throw 'Use 64-bit PowerShell: audiodg.exe is 64-bit and so is the registry view it reads.' }
if (-not $DryRun -and -not (Test-IsAdmin)) { throw 'Run this script as administrator (or add -DryRun to only check).' }

if (-not (Test-Path -LiteralPath $Dll)) { throw "DLL not found: $Dll (run 'cargo build -p sfx-apo' first)." }
$Dll = (Resolve-Path -LiteralPath $Dll).Path

$endpoint = Get-EndpointPath $EndpointId
if (-not (Test-Path -LiteralPath $endpoint)) { throw "No such render endpoint: $endpoint" }
$info = Get-EndpointInfo $endpoint
if ($info.State -ne 1) { throw "The endpoint is not active (DeviceState=$($info.State)). Connect the device first." }

$fxKey = Join-Path $endpoint 'FxProperties'
if (-not (Test-Path -LiteralPath $fxKey)) { throw "The endpoint has no FxProperties key: $fxKey" }

$slotInfo = $script:Slots[$Slot]
$clsidValue = $slotInfo.Clsid
$modesValue = $slotInfo.Modes

# One slot at a time: if we are already in another slot of this endpoint, undo that first.
foreach ($other in $script:Slots.Keys) {
    if ($other -eq $Slot) { continue }
    $record = Get-ValueRecord $fxKey $script:Slots[$other].Clsid
    if ($record.existed -and $record.value -eq $script:ApoClsid) {
        throw "Our APO is already registered in the $other slot of this endpoint. Run scripts\unregister-apo.ps1 first."
    }
}

$currentSlot = Get-ValueRecord $fxKey $clsidValue
if ($currentSlot.existed -and $currentSlot.value -ne $script:ApoClsid) {
    $who = Get-ApoFriendlyName $currentSlot.value
    if (-not $ReplaceExisting) {
        throw "The $Slot slot already holds $($currentSlot.value) ($who). Add -ReplaceExisting to put ours there; the original value is kept in the backup."
    }
    Write-Warning "The $Slot slot currently holds $($currentSlot.value) ($who); it will be replaced and restored by unregister-apo.ps1."
}

if (-not (Test-ValueKeyAccess $fxKey)) { throw "This process cannot open $fxKey with the SetValue right." }

$service = Get-Service -Name audiosrv
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$backupDir = Join-Path $script:BackupRoot "$stamp-$((Split-Path $endpoint -Leaf).Trim('{','}').Substring(0, 8))"
$installedDll = if ($InstallInSystem32) { Join-Path $env:windir "System32\$($script:DllName)" } else { Join-Path $script:InstallDir $script:DllName }

Write-Host ''
Write-Host "Endpoint : $($info.Name) ($($info.Device))"
Write-Host "           $endpoint"
Write-Host "DLL      : $Dll"
Write-Host "Install  : $installedDll"
Write-Host "Backup   : $backupDir"
Write-Host "Log      : $script:LogFile"
Write-Host "Audio svc: $($service.Status)"
Write-Host ''
Write-Host 'Changes:'
Write-Host "  - HKLM\SOFTWARE\Classes\CLSID\$script:ApoClsid  (COM class, InprocServer32 -> the installed DLL)"
Write-Host "  - HKLM\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\$script:ApoClsid  (APO description)"
Write-Host "  - endpoint FxProperties  $clsidValue = $script:ApoClsid   ($($slotInfo.Label))"
Write-Host "  - endpoint FxProperties  $modesValue = $script:ModeDefault"
Write-Host '  - a log folder that LOCAL SERVICE may write to (the APO logs its steps there)'
Write-Host "  - a config folder, $script:ConfigDir (LOCAL SERVICE reads, users may write; put config.json there)"
Write-Host "  - a shared-memory folder, $script:RunDir (LOCAL SERVICE and users may both write it)"
Write-Host '  - the Windows Audio service is restarted'
Write-Host ''

if ($DryRun) { Write-Host '[dry-run] all checks passed; nothing was changed.'; return }
if (-not $Yes) {
    if ((Read-Host 'Type YES to continue') -ne 'YES') { Write-Host 'Cancelled.'; return }
}

# ---- 2. backup (abort if it cannot be written) -------------------------------------------
New-Item -ItemType Directory -Path $backupDir -Force | Out-Null
$regExport = Join-Path $backupDir 'FxProperties.reg'
$regPath = 'HKLM\' + $fxKey.Substring('HKLM:\'.Length)
& reg.exe export $regPath $regExport /y | Out-Null
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $regExport)) { throw "Could not export $regPath; nothing was changed." }

$originals = @((Get-ValueRecord $fxKey $clsidValue), (Get-ValueRecord $fxKey $modesValue))
if ($originals[0].existed -and $originals[0].value -eq $script:ApoClsid) {
    # Already registered by us in this slot: the current values are not the originals. Take them
    # from the oldest backup of this endpoint and slot that saw something else there; otherwise
    # assume "absent". (Backups from before -Slot existed have no 'slot' field: they are Efx.)
    $older = Get-ChildItem -LiteralPath $script:BackupRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'backup.json') } | Sort-Object Name |
        ForEach-Object { Get-Content -LiteralPath (Join-Path $_.FullName 'backup.json') -Raw | ConvertFrom-Json } |
        Where-Object { $_.endpoint -eq $endpoint -and $(if ($_.slot) { $_.slot } else { 'Efx' }) -eq $Slot -and $_.values[0].value -ne $script:ApoClsid } |
        Select-Object -First 1
    if ($older) { $originals = @($older.values) }
    else {
        Write-Warning 'Already registered and no earlier backup found: recording the original values as absent.'
        $originals = @(
            [pscustomobject]@{ name = $clsidValue; existed = $false; kind = $null; value = $null },
            [pscustomobject]@{ name = $modesValue; existed = $false; kind = $null; value = $null })
    }
}
$backup = [pscustomobject]@{
    created      = (Get-Date).ToString('o')
    slot         = $Slot
    endpoint     = $endpoint
    clsid        = $script:ApoClsid
    installedDll = $installedDll
    values       = $originals
}
$backupFile = Join-Path $backupDir 'backup.json'
$backup | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $backupFile -Encoding UTF8
if (-not (Get-Content -LiteralPath $backupFile -Raw | ConvertFrom-Json)) { throw 'The backup file is unreadable; nothing was changed.' }
Write-Host "Backup written: $backupDir"

# ---- 3. apply ----------------------------------------------------------------------------
try {
    New-LogDirectory
    New-ConfigDirectory
    New-RunDirectory
    Stop-AudioService

    Remove-InstalledDll    # from either location, so switching between them leaves one copy
    if (-not $InstallInSystem32) { New-Item -ItemType Directory -Path $script:InstallDir -Force | Out-Null }
    Copy-Item -LiteralPath $Dll -Destination $installedDll -Force

    New-Item -Path $script:ComKey -Force | Out-Null
    Set-ItemProperty -LiteralPath $script:ComKey -Name '(default)' -Value $script:ApoName
    New-Item -Path "$script:ComKey\InprocServer32" -Force | Out-Null
    Set-ItemProperty -LiteralPath "$script:ComKey\InprocServer32" -Name '(default)' -Value $installedDll
    Set-ItemProperty -LiteralPath "$script:ComKey\InprocServer32" -Name 'ThreadingModel' -Value 'Both'

    New-Item -Path $script:ApoKey -Force | Out-Null
    $apo = @{
        FriendlyName = @('String', $script:ApoName);  Copyright = @('String', 'System Audio FX contributors')
        MajorVersion = @('DWord', 1);  MinorVersion = @('DWord', 0)
        Flags = @('DWord', 13)   # in place + same sample rate + same sample size; matches REGISTRATION_FLAGS in com.rs
        MinInputConnections = @('DWord', 1);  MaxInputConnections = @('DWord', 1)
        MinOutputConnections = @('DWord', 1); MaxOutputConnections = @('DWord', 1)
        MaxInstances = @('DWord', -1);  NumAPOInterfaces = @('DWord', 1)
        APOInterface0 = @('String', $script:IidApo)
    }
    foreach ($name in $apo.Keys) {
        New-ItemProperty -LiteralPath $script:ApoKey -Name $name -PropertyType $apo[$name][0] -Value $apo[$name][1] -Force | Out-Null
    }

    Set-RegistryValue $fxKey $modesValue ([string[]]@($script:ModeDefault)) 'MultiString'
    Set-RegistryValue $fxKey $clsidValue $script:ApoClsid 'String'
    Write-Host 'Registration written.'
}
catch {
    Write-Warning "Failed: $($_.Exception.Message) -- rolling back."
    foreach ($record in $backup.values) { Restore-ValueRecord $fxKey $record }
    Remove-ApoRegistration
    Remove-InstalledDll
    throw
}
finally {
    Start-AudioService
}

Write-Host ''
Write-Host 'Done. Now START MUSIC on that device (it should be about 12 dB quieter),'
Write-Host 'and while it plays run:  scripts\check-apo.ps1   (it must say LOADED).'
Write-Host "Undo:         scripts\unregister-apo.ps1   (backup: $backupDir)"
