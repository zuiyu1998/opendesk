$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class AudioToggleSmoke {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc cb, IntPtr lParam);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hWnd, StringBuilder text, int max);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr hWnd, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hWnd, ref POINT p);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@
try { [AudioToggleSmoke]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null } catch { [AudioToggleSmoke]::SetProcessDPIAware() | Out-Null }

$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\debug\opendesk.exe'
$token = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'

function Find-AppWindow([int]$processId) {
  $script:foundWindow = [IntPtr]::Zero
  $cb = [AudioToggleSmoke+EnumWindowsProc] {
    param([IntPtr]$hWnd, [IntPtr]$lParam)
    $owner = [uint32]0
    [AudioToggleSmoke]::GetWindowThreadProcessId($hWnd, [ref]$owner) | Out-Null
    if ($owner -eq $processId -and [AudioToggleSmoke]::IsWindowVisible($hWnd)) {
      $text = New-Object System.Text.StringBuilder 512
      [AudioToggleSmoke]::GetWindowText($hWnd, $text, 512) | Out-Null
      if ($text.ToString().Contains('host & connect')) { $script:foundWindow = $hWnd; return $false }
    }
    return $true
  }
  [AudioToggleSmoke]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
  return $script:foundWindow
}

function Click-ClientPoint([IntPtr]$handle, [double]$fx, [double]$fy) {
  $client = [AudioToggleSmoke+RECT]::new()
  [AudioToggleSmoke]::GetClientRect($handle, [ref]$client) | Out-Null
  $w = $client.Right - $client.Left
  $h = $client.Bottom - $client.Top
  $origin = [AudioToggleSmoke+POINT]::new()
  [AudioToggleSmoke]::ClientToScreen($handle, [ref]$origin) | Out-Null
  $x = [int]($origin.X + $fx * $w)
  $y = [int]($origin.Y + $fy * $h)
  [AudioToggleSmoke]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 250
  [AudioToggleSmoke]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 60
  [AudioToggleSmoke]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 250
  Write-Host "CLICK $x,$y"
}

function Prepare-GuiWindow([int]$processId) {
  Start-Sleep -Seconds 4
  $handle = Find-AppWindow $processId
  if ($handle -eq [IntPtr]::Zero) { throw 'app window not found' }
  [AudioToggleSmoke]::ShowWindow($handle, 9) | Out-Null
  [AudioToggleSmoke]::SetWindowPos($handle, [IntPtr](-1), 0, 0, 0, 0, 0x11) | Out-Null
  [AudioToggleSmoke]::SetForegroundWindow($handle) | Out-Null
  Start-Sleep -Milliseconds 1200
  return $handle
}

# ---------- Phase 1: GUI host, mute while headless client is connected ----------
$hostDir = Join-Path $root 'target\audio-toggle-host'
if (Test-Path $hostDir) { Remove-Item -Recurse -Force $hostDir }
New-Item -ItemType Directory -Path $hostDir | Out-Null
$env:OPENDESK_HOME = $hostDir
$hostGui = Start-Process -FilePath $exe -PassThru -WindowStyle Normal -RedirectStandardOutput (Join-Path $hostDir 'gui.out') -RedirectStandardError (Join-Path $hostDir 'gui.err')
try {
  $handle = Prepare-GuiWindow $hostGui.Id
  Click-ClientPoint $handle (0.065 + 0.10) (0.835 + 0.0325)   # Start sharing
  Start-Sleep -Seconds 2
  $hostToken = (Get-Content (Join-Path $hostDir 'token') -Raw).Trim()
  Write-Host "HOST_TOKEN_LEN=$($hostToken.Length)"

  $clientOut = Join-Path $hostDir 'client.out'
  $clientErr = Join-Path $hostDir 'client.err'
  $client = Start-Process -FilePath $exe -ArgumentList 'connect','127.0.0.1:47820','--token',$hostToken,'--headless','10' -PassThru -WindowStyle Hidden -RedirectStandardOutput $clientOut -RedirectStandardError $clientErr
  Start-Sleep -Seconds 4
  Click-ClientPoint $handle (0.29 + 0.085) (0.835 + 0.0325)    # Mute host audio
  Write-Host 'MUTED_HOST_AUDIO'
  $client.WaitForExit(15000) | Out-Null
  Write-Host '=== headless client (muted mid-session) ==='
  Get-Content $clientOut -Encoding utf8 -ErrorAction SilentlyContinue | Select-String -Pattern '压测|音频' | ForEach-Object { $_.Line }
}
finally {
  Stop-Process -Id $hostGui.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
}

# ---------- Phase 2: GUI client, F4 mutes remote playback ----------
$clientDir = Join-Path $root 'target\audio-toggle-client'
if (Test-Path $clientDir) { Remove-Item -Recurse -Force $clientDir }
New-Item -ItemType Directory -Path $clientDir | Out-Null
@"
[client]
last_host = "127.0.0.1:47871"
token = "$token"
"@ | Set-Content -Path (Join-Path $clientDir 'config.toml') -Encoding ascii
$shot = Join-Path $root 'target\gui-audio-muted.png'
if (Test-Path $shot) { Remove-Item -Force $shot }
$env:OPENDESK_HOME = $clientDir
$env:OPENDESK_SCREENSHOT = $shot
$env:OPENDESK_SCREENSHOT_DELAY = '18'

$hostProc = Start-Process -FilePath $exe -ArgumentList 'host','--test-pattern','--bind','127.0.0.1','--port','47871','--token',$token,'--no-id' -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $clientDir 'host.out') -RedirectStandardError (Join-Path $clientDir 'host.err')
Start-Sleep -Milliseconds 1500
$clientGui = Start-Process -FilePath $exe -PassThru -WindowStyle Normal -RedirectStandardOutput (Join-Path $clientDir 'gui.out') -RedirectStandardError (Join-Path $clientDir 'gui.err')
try {
  $handle = Prepare-GuiWindow $clientGui.Id
  Click-ClientPoint $handle (0.545 + 0.10) (0.465 + 0.0325)   # Connect
  Start-Sleep -Seconds 6
  [AudioToggleSmoke]::SetForegroundWindow($handle) | Out-Null
  [System.Windows.Forms.SendKeys]::SendWait('{F4}')
  Write-Host 'SENT_F4'
  $deadline = (Get-Date).AddSeconds(25)
  while ((Get-Date) -lt $deadline -and -not (Test-Path $shot)) { Start-Sleep -Milliseconds 300 }
  if (-not (Test-Path $shot)) { throw 'screenshot not produced' }
  Write-Host "SHOT=$shot $((Get-Item $shot).Length) bytes"
}
finally {
  Stop-Process -Id $clientGui.Id -Force -ErrorAction SilentlyContinue
  Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 500
}
