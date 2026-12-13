param(
  [string]$ShotName = 'gui-launcher.png'
)
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$liveDir = Join-Path $root 'target\gui-smoke'
if (Test-Path $liveDir) { Remove-Item -Recurse -Force $liveDir }
New-Item -ItemType Directory -Path $liveDir | Out-Null
$env:OPENDESK_HOME = $liveDir
$shot = Join-Path $root ('target\' + $ShotName)
if (Test-Path $shot) { Remove-Item -Force $shot }
$env:OPENDESK_SCREENSHOT = $shot
$exe = Join-Path $root 'target\debug\opendesk.exe'
if (-not (Test-Path $exe)) { throw "missing $exe; run cargo build first" }

$outLog = Join-Path $liveDir 'gui.out'
$errLog = Join-Path $liveDir 'gui.err'
$gui = Start-Process -FilePath $exe -PassThru -WindowStyle Normal -RedirectStandardOutput $outLog -RedirectStandardError $errLog
try {
  $deadline = (Get-Date).AddSeconds(30)
  while ((Get-Date) -lt $deadline -and -not (Test-Path $shot)) {
    Start-Sleep -Milliseconds 300
    if ($gui.HasExited) { throw 'GUI process exited early' }
  }
  if (-not (Test-Path $shot)) { throw 'screenshot not produced within 30s' }
  Start-Sleep -Milliseconds 500
  $file = Get-Item $shot
  Write-Host "GUI_SMOKE_OK $($file.FullName) $($file.Length) bytes"
}
finally {
  Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 300
  $errors = Get-Content $errLog -ErrorAction SilentlyContinue | Select-String -Pattern 'panicked|ERROR'
  if ($errors) {
    Write-Host '--- gui.err errors ---'
    $errors | ForEach-Object { $_.Line }
  }
}
