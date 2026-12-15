<#
.SYNOPSIS
    Diagnostic: records what Windows does with our APO while the audio service restarts.
    Run from an elevated PowerShell, with music PLAYING on the registered device.

.DESCRIPTION
    Uses Process Monitor (Microsoft Sysinternals). If it is not installed it asks, then
    downloads it from download.sysinternals.com into %LOCALAPPDATA%\system-audio-fx\tools\procmon
    and checks that it is signed by Microsoft. Then it
      1. starts a capture of the whole system,
      2. restarts the Windows Audio service (the sound stops briefly; press play again if needed),
      3. waits, stops the capture, converts it to CSV,
      4. prints every event that touches our CLSID, our DLL or our log folder, and who did it.
    Nothing is changed on the system besides the audio service restart.
    Output files: %ProgramData%\system-audio-fx\trace\

.PARAMETER Seconds
    How long to capture after the restart. Default 25.

.PARAMETER Pattern
    Regular expressions; an event is reported when its line matches any of them.
    Default: our CLSID, our DLL name and our folders. For a differential test with
    Equalizer APO use: -Pattern 'EqualizerAPO','Equalizer APO' -Name eapo

.PARAMETER Name
    Base name of the output files (default 'apo'), so a second trace does not overwrite the first.
#>
[CmdletBinding()]
param(
    [int]$Seconds = 25,
    [string]$ProcmonDir,
    [string[]]$Pattern = @('C2F56748', 'sfx_apo', 'system-audio-fx'),
    [ValidatePattern('^[A-Za-z0-9_-]+$')]
    [string]$Name = 'apo'
)

$ErrorActionPreference = 'Stop'
function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    return ([Security.Principal.WindowsPrincipal]$id).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}
$script:LogFile = Join-Path $env:ProgramData 'system-audio-fx\logs\apo.log'

if (-not (Test-IsAdmin)) { throw 'Run this script as administrator.' }
if (-not $ProcmonDir) { $ProcmonDir = Join-Path $env:LOCALAPPDATA 'system-audio-fx\tools\procmon' }
$exe = Join-Path $ProcmonDir 'Procmon64.exe'

if (-not (Test-Path -LiteralPath $exe)) {
    Write-Host 'Process Monitor (Microsoft Sysinternals) is not installed.'
    if ((Read-Host "Download it from download.sysinternals.com into $ProcmonDir ? Type YES") -ne 'YES') { Write-Host 'Cancelled.'; return }
    New-Item -ItemType Directory -Path $ProcmonDir -Force | Out-Null
    $zip = Join-Path $ProcmonDir 'ProcessMonitor.zip'
    Invoke-WebRequest -Uri 'https://download.sysinternals.com/files/ProcessMonitor.zip' -OutFile $zip -UseBasicParsing
    Expand-Archive -LiteralPath $zip -DestinationPath $ProcmonDir -Force
    $sig = Get-AuthenticodeSignature -LiteralPath $exe
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notmatch 'O=Microsoft Corporation') {
        Remove-Item -LiteralPath $ProcmonDir -Recurse -Force
        throw 'The downloaded Procmon64.exe is not validly signed by Microsoft; it was deleted.'
    }
}

$work = Join-Path $env:ProgramData 'system-audio-fx\trace'
New-Item -ItemType Directory -Path $work -Force | Out-Null
$pml = Join-Path $work "$Name.pml"
$csv = Join-Path $work "$Name.csv"
$hits = Join-Path $work "$Name-hits.txt"
Remove-Item -LiteralPath $pml, $csv, $hits -ErrorAction SilentlyContinue

Write-Host 'Starting the capture...'
Start-Process -FilePath $exe -ArgumentList '/AcceptEula', '/Quiet', '/Minimized', '/BackingFile', "`"$pml`""
Start-Sleep -Seconds 6

Write-Host 'Restarting the Windows Audio service. Make sure music is playing; press play again after the restart.'
Restart-Service -Name audiosrv -Force
Write-Host "Capturing for $Seconds seconds..."
Start-Sleep -Seconds $Seconds

Write-Host 'Stopping the capture...'
Start-Process -FilePath $exe -ArgumentList '/AcceptEula', '/Terminate' -Wait
$deadline = (Get-Date).AddSeconds(30)
while ((Get-Process -Name Procmon64 -ErrorAction SilentlyContinue) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
if (-not (Test-Path -LiteralPath $pml)) { throw "No capture file was written: $pml" }

Write-Host 'Converting to CSV (can take a minute)...'
Start-Process -FilePath $exe -ArgumentList '/AcceptEula', '/OpenLog', "`"$pml`"", '/SaveAs', "`"$csv`"" -Wait
if (-not (Test-Path -LiteralPath $csv)) { throw "The CSV was not written: $csv" }

$total = (Select-String -LiteralPath $csv -Pattern 'audiodg.exe' -SimpleMatch | Measure-Object).Count
Write-Host ''
Write-Host "Events from audiodg.exe in the capture: $total   (0 would mean the capture missed the audio engine)"

$lines = Select-String -LiteralPath $csv -Pattern $Pattern | ForEach-Object { $_.Line }
$names = 'Time', 'Process', 'PID', 'Operation', 'Path', 'Result', 'Detail'
# Procmon's own files and Explorer browsing the folders would only add noise.
$rows = @($lines | ConvertFrom-Csv -Header $names | Where-Object { $_.Process -notmatch '^(Procmon|Procmon64|Explorer)\.exe$' })
Write-Host "Pattern: $($Pattern -join ' | ')"
$rows | Select-Object Time, Process, PID, Operation, Path, Result | Format-Table -AutoSize -Wrap | Out-String -Width 250 | Set-Content -LiteralPath $hits -Encoding UTF8

Write-Host ''
Write-Host "Events that touch our CLSID / DLL / folders: $($rows.Count)"
Write-Host 'Per process and result:'
$rows | Group-Object Process, Result | Sort-Object Count -Descending | Select-Object -First 12 Count, Name | Format-Table -AutoSize | Out-String -Width 200 | Write-Host
Write-Host 'First events from audiodg.exe or svchost.exe (the audio engine):'
$rows | Where-Object { $_.Process -match 'audiodg|svchost' } | Select-Object -First 25 Time, Process, Operation, Path, Result | Format-Table -AutoSize -Wrap | Out-String -Width 250 | Write-Host
Write-Host "Everything saved in: $work"
Write-Host ''
if (Test-Path -LiteralPath $script:LogFile) { Write-Host 'APO log:'; Get-Content -LiteralPath $script:LogFile -Tail 25 | ForEach-Object { "  $_" } }
else { Write-Host 'The APO wrote no log file.' }
