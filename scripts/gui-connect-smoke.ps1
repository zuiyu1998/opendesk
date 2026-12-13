$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class GuiConnectSmoke {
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
try { [GuiConnectSmoke]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null } catch { [GuiConnectSmoke]::SetProcessDPIAware() | Out-Null }

$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $root 'target\gui-connect-smoke'
if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
New-Item -ItemType Directory -Path $dir | Out-Null
$token = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef'
@"
[client]
last_host = "127.0.0.1:47850"
token = "$token"
"@ | Set-Content -Path (Join-Path $dir 'config.toml') -Encoding ascii

$env:OPENDESK_HOME = $dir
$shot = Join-Path $root 'target\gui-connected.png'
if (Test-Path $shot) { Remove-Item -Force $shot }
$env:OPENDESK_SCREENSHOT = $shot
$env:OPENDESK_SCREENSHOT_DELAY = '14'

$exe = Join-Path $root 'target\debug\opendesk.exe'
$hostProc = Start-Process -FilePath $exe -ArgumentList 'host','--test-pattern','--bind','127.0.0.1','--port','47850','--token',$token,'--no-id','--no-audio' -PassThru -WindowStyle Hidden -RedirectStandardOutput (Join-Path $dir 'host.out') -RedirectStandardError (Join-Path $dir 'host.err')
Start-Sleep -Milliseconds 1500
$gui = Start-Process -FilePath $exe -PassThru -WindowStyle Normal -RedirectStandardOutput (Join-Path $dir 'gui.out') -RedirectStandardError (Join-Path $dir 'gui.err')
try {
  Start-Sleep -Seconds 4
  $script:found = [IntPtr]::Zero
  $cb = [GuiConnectSmoke+EnumWindowsProc] {
    param([IntPtr]$hWnd, [IntPtr]$lParam)
    $owner = [uint32]0
    [GuiConnectSmoke]::GetWindowThreadProcessId($hWnd, [ref]$owner) | Out-Null
    if ($owner -eq $gui.Id -and [GuiConnectSmoke]::IsWindowVisible($hWnd)) {
      $text = New-Object System.Text.StringBuilder 512
      [GuiConnectSmoke]::GetWindowText($hWnd, $text, 512) | Out-Null
      if ($text.ToString().Contains('host & connect')) { $script:found = $hWnd; return $false }
    }
    return $true
  }
  [GuiConnectSmoke]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
  if ($script:found -eq [IntPtr]::Zero) { throw 'app window not found' }
  [GuiConnectSmoke]::ShowWindow($script:found, 9) | Out-Null
  [GuiConnectSmoke]::SetWindowPos($script:found, [IntPtr](-1), 0, 0, 0, 0, 0x11) | Out-Null
  [GuiConnectSmoke]::SetForegroundWindow($script:found) | Out-Null
  Start-Sleep -Milliseconds 1200

  $clientRect = [GuiConnectSmoke+RECT]::new()
  [GuiConnectSmoke]::GetClientRect($script:found, [ref]$clientRect) | Out-Null
  $cw = $clientRect.Right - $clientRect.Left
  $ch = $clientRect.Bottom - $clientRect.Top
  $origin = [GuiConnectSmoke+POINT]::new()
  [GuiConnectSmoke]::ClientToScreen($script:found, [ref]$origin) | Out-Null
  # Connect button: R_CONNECTBUTTON = [0.545, 0.465, 0.20, 0.065]
  $x = [int]($origin.X + (0.545 + 0.10) * $cw)
  $y = [int]($origin.Y + (0.465 + 0.0325) * $ch)
  [GuiConnectSmoke]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 300
  [GuiConnectSmoke]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 60
  [GuiConnectSmoke]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
  Write-Host "CLICKED CONNECT at $x,$y (client $cw x $ch)"

  $deadline = (Get-Date).AddSeconds(25)
  while ((Get-Date) -lt $deadline -and -not (Test-Path $shot)) { Start-Sleep -Milliseconds 300 }
  if (-not (Test-Path $shot)) { throw 'screenshot not produced' }
  Write-Host "SHOT=$shot $((Get-Item $shot).Length) bytes"
}
finally {
  Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
  Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 400
  Write-Host '--- gui.err tail ---'
  Get-Content (Join-Path $dir 'gui.err') -Tail 8 -ErrorAction SilentlyContinue
  Write-Host '--- host.err tail ---'
  Get-Content (Join-Path $dir 'host.err') -Tail 6 -ErrorAction SilentlyContinue
}
