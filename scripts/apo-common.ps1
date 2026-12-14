# Shared by register-apo.ps1, unregister-apo.ps1 and check-apo.ps1 (dot-sourced).
# Keep this file ASCII only: Windows PowerShell 5.1 reads it in the ANSI code page.

$script:ApoClsid        = '{C2F56748-6E41-4EA0-BE72-FB8C8CE9A401}'   # CLSID_SFX_APO in crates/sfx-apo/src/com.rs
$script:ApoName         = 'System Audio FX'
$script:DllName         = 'sfx_apo.dll'
$script:InstallDir      = Join-Path $env:ProgramFiles 'system-audio-fx'
$script:BackupRoot      = Join-Path $env:ProgramData 'system-audio-fx\backup'
$script:LogDir          = Join-Path $env:ProgramData 'system-audio-fx\logs'
$script:LogFile         = Join-Path $script:LogDir 'apo.log'
$script:ConfigDir       = Join-Path $env:ProgramData 'system-audio-fx\config'
$script:ConfigFile      = Join-Path $script:ConfigDir 'config.json'
$script:RunDir          = Join-Path $env:ProgramData 'system-audio-fx\run'

$script:RenderRoot      = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render'
$script:ComKey          = "HKLM:\SOFTWARE\Classes\CLSID\$($script:ApoClsid)"
$script:ApoKey          = "HKLM:\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\$($script:ApoClsid)"

# Effect slots of an endpoint (values under FxProperties). Each slot has a CLSID value
# (PKEY_FX_*EffectClsid, property index 5/6/7) and the processing modes it supports
# (PKEY_*FX_ProcessingModes_Supported_For_Streaming, same index).
#   Sfx = stream effect (before the mix), Mfx = mode effect (after the mix, per mode),
#   Efx = endpoint effect. Equalizer APO uses Sfx + Mfx on this PC (see D-27).
$script:Slots = [ordered]@{
    Efx = @{ Label = 'EFX (endpoint)'; Clsid = '{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7'; Modes = '{d3993a3f-99c2-4402-b5ec-a92a0367664b},7' }
    Sfx = @{ Label = 'SFX (stream)';   Clsid = '{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5'; Modes = '{d3993a3f-99c2-4402-b5ec-a92a0367664b},5' }
    Mfx = @{ Label = 'MFX (mode)';     Clsid = '{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},6'; Modes = '{d3993a3f-99c2-4402-b5ec-a92a0367664b},6' }
}
$script:ModeDefault     = '{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}'   # AUDIO_SIGNALPROCESSINGMODE_DEFAULT

# IAudioProcessingObject, the one interface listed in the APO registration.
$script:IidApo          = '{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}'

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    return ([Security.Principal.WindowsPrincipal]$id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-EndpointPath([string]$EndpointId) {
    $guid = $EndpointId.Trim('{', '}').ToLowerInvariant()
    if ($guid -notmatch '^[0-9a-f]{8}-([0-9a-f]{4}-){3}[0-9a-f]{12}$') { throw "Not a valid endpoint GUID: $EndpointId" }
    return Join-Path $script:RenderRoot "{$guid}"
}

function Get-EndpointInfo([string]$EndpointPath) {
    $props = Get-ItemProperty -LiteralPath (Join-Path $EndpointPath 'Properties') -ErrorAction SilentlyContinue
    return [pscustomobject]@{
        Name   = $props.'{a45c254e-df1c-4efd-8020-67d146a850e0},2'
        Device = $props.'{b3f8fa53-0004-438e-9003-51a46e139bfc},6'
        State  = (Get-ItemProperty -LiteralPath $EndpointPath).DeviceState
    }
}

# Reads one value of a key as a plain record, so the backup can recreate or delete it later.
function Get-ValueRecord([string]$KeyPath, [string]$Name) {
    $key = Get-Item -LiteralPath $KeyPath
    if ($key.GetValueNames() -contains $Name) {
        return [pscustomobject]@{ name = $Name; existed = $true
                                  kind = $key.GetValueKind($Name).ToString(); value = $key.GetValue($Name) }
    }
    return [pscustomobject]@{ name = $Name; existed = $false; kind = $null; value = $null }
}

# The endpoint's FxProperties key gives Administrators SetValue but NOT CreateSubKey, so the
# PowerShell registry provider (which asks for full write access) is refused. These helpers open
# the key with exactly the SetValue right.
function Open-ValueKey([string]$KeyPath) {
    $sub = $KeyPath.Substring('HKLM:\'.Length)
    $key = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey($sub,
        [Microsoft.Win32.RegistryKeyPermissionCheck]::ReadWriteSubTree,
        [System.Security.AccessControl.RegistryRights]::SetValue)
    if (-not $key) { throw "Cannot open $KeyPath to write values." }
    return $key
}

function Set-RegistryValue([string]$KeyPath, [string]$Name, $Value, [string]$Kind) {
    $key = Open-ValueKey $KeyPath
    try { $key.SetValue($Name, $Value, [Microsoft.Win32.RegistryValueKind]$Kind) } finally { $key.Close() }
}

function Remove-RegistryValue([string]$KeyPath, [string]$Name) {
    $key = Open-ValueKey $KeyPath
    try { $key.DeleteValue($Name, $false) } finally { $key.Close() }
}

# Proves the right can be obtained, without writing anything.
function Test-ValueKeyAccess([string]$KeyPath) {
    try { (Open-ValueKey $KeyPath).Close(); return $true } catch { return $false }
}

function Restore-ValueRecord([string]$KeyPath, $Record) {
    if ($Record.existed) {
        $value = $Record.value
        if ($Record.kind -eq 'MultiString') { $value = [string[]]@($value) }
        Set-RegistryValue $KeyPath $Record.name $value $Record.kind
    } else {
        Remove-RegistryValue $KeyPath $Record.name
    }
}

# Friendly name of an APO from its registration, for messages ("WM audio GFX APO").
function Get-ApoFriendlyName([string]$Clsid) {
    $key = "HKLM:\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\$Clsid"
    if (Test-Path -LiteralPath $key) { return (Get-ItemProperty -LiteralPath $key).FriendlyName }
    return $null
}

function Stop-AudioService {
    Write-Host 'Stopping the Windows Audio service (sound stops for a few seconds)...'
    Stop-Service -Name audiosrv -Force
    (Get-Service -Name audiosrv).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30))
    # audiodg.exe holds the APO DLL open until it exits.
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Process -Name audiodg -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 250 }
}

function Start-AudioService {
    Start-Service -Name audiosrv
    (Get-Service -Name audiosrv).WaitForStatus('Running', [TimeSpan]::FromSeconds(30))
    Write-Host 'Windows Audio service is running again.'
}

function Remove-ApoRegistration {
    foreach ($key in @($script:ComKey, $script:ApoKey)) {
        if (Test-Path -LiteralPath $key) { Remove-Item -LiteralPath $key -Recurse -Force }
    }
}

function Remove-InstalledDll {
    # The DLL can live in Program Files (default) or in System32 (register-apo.ps1 -InstallInSystem32).
    foreach ($dll in @((Join-Path $script:InstallDir $script:DllName), (Join-Path $env:windir "System32\$($script:DllName)"))) {
        if (Test-Path -LiteralPath $dll) {
            try { Remove-Item -LiteralPath $dll -Force }
            catch { Write-Warning "Could not delete $dll (still loaded?). Delete it by hand after a reboot." }
        }
    }
    if ((Test-Path -LiteralPath $script:InstallDir) -and -not (Get-ChildItem -LiteralPath $script:InstallDir -Force)) {
        Remove-Item -LiteralPath $script:InstallDir -Force
    }
}

# The APO runs as LocalService, which cannot write under ProgramData by default. Only this one
# folder is opened to it (S-1-5-19 = LOCAL SERVICE), and the APO never creates folders itself.
function New-LogDirectory {
    New-Item -ItemType Directory -Path $script:LogDir -Force | Out-Null
    & icacls.exe $script:LogDir /grant '*S-1-5-19:(OI)(CI)M' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls failed on $script:LogDir" }
}

# The config folder (D-35): the APO runs as LocalService and only reads it (S-1-5-19, read);
# normal users may write it (S-1-5-32-545 = Users, modify), so the tray service can save presets
# without administrator rights. The script never creates or changes config.json itself.
function New-ConfigDirectory {
    New-Item -ItemType Directory -Path $script:ConfigDir -Force | Out-Null
    & icacls.exe $script:ConfigDir /grant '*S-1-5-19:(OI)(CI)R' '*S-1-5-32-545:(OI)(CI)M' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls failed on $script:ConfigDir" }
}

# The shared-memory folder (D-46): the APO (LOCAL SERVICE, S-1-5-19) creates and writes the
# memory-mapped file here, the tray (a normal user, S-1-5-32-545 = Users) opens and writes it
# too, so both get modify. A file made by either side inherits this.
function New-RunDirectory {
    New-Item -ItemType Directory -Path $script:RunDir -Force | Out-Null
    & icacls.exe $script:RunDir /grant '*S-1-5-19:(OI)(CI)M' '*S-1-5-32-545:(OI)(CI)M' | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls failed on $script:RunDir" }
}
