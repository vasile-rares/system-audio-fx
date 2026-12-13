<#
.SYNOPSIS
    Shows whether the APO is registered, installed and loaded. Read-only.
    "Loaded in audiodg" is only visible from an elevated PowerShell, and only while some
    audio is playing on the endpoint.
#>
[CmdletBinding()]
param([string]$EndpointId)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'apo-common.ps1')

function Show($label, $value) { Write-Host ('{0,-22} {1}' -f $label, $value) }

Show 'Administrator' (Test-IsAdmin)
Show 'Audio service' (Get-Service -Name audiosrv).Status
Show 'COM class' (Test-Path -LiteralPath $script:ComKey)
if (Test-Path -LiteralPath "$script:ComKey\InprocServer32") {
    Show '  server' (Get-ItemProperty -LiteralPath "$script:ComKey\InprocServer32").'(default)'
}
Show 'APO registration' (Test-Path -LiteralPath $script:ApoKey)
$dll = Join-Path $script:InstallDir $script:DllName
$dllSystem32 = Join-Path $env:SystemRoot "System32\$($script:DllName)"
Show 'DLL installed' ((Test-Path -LiteralPath $dll) -or (Test-Path -LiteralPath $dllSystem32))

Write-Host ''
Write-Host 'Endpoints where our APO is an effect:'
$found = $false
foreach ($key in Get-ChildItem -LiteralPath $script:RenderRoot) {
    $fx = Join-Path $key.PSPath 'FxProperties'
    if (-not (Test-Path -LiteralPath $fx)) { continue }
    foreach ($slot in $script:Slots.Keys) {
        if ((Get-Item -LiteralPath $fx).GetValue($script:Slots[$slot].Clsid) -eq $script:ApoClsid) {
            $info = Get-EndpointInfo $key.PSPath
            Show "  $($key.PSChildName)" "$($info.Name) ($($info.Device)), state $($info.State), slot $($script:Slots[$slot].Label)"
            $found = $true
        }
    }
}
if (-not $found) { Write-Host '  (none)' }

Write-Host ''
$audiodg = Get-Process -Name audiodg -ErrorAction SilentlyContinue
if (-not $audiodg) { Show 'audiodg.exe' 'not running (starts when audio plays)' }
elseif (-not (Test-IsAdmin)) { Show 'APO in audiodg' 'unknown (run as administrator to see the modules)' }
else {
    try {
        $loaded = $audiodg.Modules | Where-Object { $_.ModuleName -eq $script:DllName }
        Show 'APO in audiodg' $(if ($loaded) { "LOADED ($($loaded.FileName))" } else { 'not loaded (is something PLAYING on that device? Windows creates the APO only when a stream opens)' })
    } catch { Show 'APO in audiodg' 'unknown (run as administrator to see the modules)' }
}

Write-Host ''
Write-Host 'Recent audiodg crashes (Application log):'
$crashes = Get-WinEvent -FilterHashtable @{ LogName = 'Application'; Id = 1000; StartTime = (Get-Date).AddHours(-2) } -ErrorAction SilentlyContinue |
    Where-Object { $_.Message -match 'audiodg' } | Select-Object -First 3
if ($crashes) { $crashes | ForEach-Object { Write-Host ("  {0}  {1}" -f $_.TimeCreated, ($_.Message -split "`n")[0]) } } else { Write-Host '  (none in the last 2 hours)' }

Write-Host ''
Write-Host "APO log ($script:LogFile), last 25 lines:"
if (Test-Path -LiteralPath $script:LogFile) { Get-Content -LiteralPath $script:LogFile -Tail 25 | ForEach-Object { "  $_" } }
else { Write-Host '  (no log yet: the APO has not been asked to load, or the folder is missing)' }
