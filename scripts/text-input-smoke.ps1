$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class TextInputSmoke {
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
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hWnd, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hWnd, ref POINT p);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
}
"@

# Make this script DPI-aware so window/client coordinates map to physical pixels.
try { [TextInputSmoke]::SetProcessDpiAwarenessContext([IntPtr](-4)) | Out-Null } catch { [TextInputSmoke]::SetProcessDPIAware() | Out-Null }

$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $root 'target\text-input-smoke'
if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
New-Item -ItemType Directory -Path $dir | Out-Null
$env:OPENDESK_HOME = $dir
$shot = Join-Path $root 'target\gui-typed.png'
if (Test-Path $shot) { Remove-Item -Force $shot }
$env:OPENDESK_SCREENSHOT = $shot
$env:OPENDESK_SCREENSHOT_DELAY = '12'

function Click-ClientPoint([IntPtr]$handle, [double]$fx, [double]$fy) {
  $client = [TextInputSmoke+RECT]::new()
  [TextInputSmoke]::GetClientRect($handle, [ref]$client) | Out-Null
  $w = $client.Right - $client.Left
  $h = $client.Bottom - $client.Top
  $origin = [TextInputSmoke+POINT]::new()
  [TextInputSmoke]::ClientToScreen($handle, [ref]$origin) | Out-Null
  $x = [int]($origin.X + $fx * $w)
  $y = [int]($origin.Y + $fy * $h)
  [TextInputSmoke]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 250
  [TextInputSmoke]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 60
  [TextInputSmoke]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
  Start-Sleep -Milliseconds 250
  Write-Host "CLICK $x,$y (client $w x $h)"
}

$exe = Join-Path $root 'target\debug\opendesk.exe'
$gui = Start-Process -FilePath $exe -PassThru -WindowStyle Normal -RedirectStandardOutput (Join-Path $dir 'gui.out') -RedirectStandardError (Join-Path $dir 'gui.err')
try {
  Start-Sleep -Seconds 4
  $script:found = [IntPtr]::Zero
  $cb = [TextInputSmoke+EnumWindowsProc] {
    param([IntPtr]$hWnd, [IntPtr]$lParam)
    $owner = [uint32]0
    [TextInputSmoke]::GetWindowThreadProcessId($hWnd, [ref]$owner) | Out-Null
    if ($owner -eq $gui.Id -and [TextInputSmoke]::IsWindowVisible($hWnd)) {
      $text = New-Object System.Text.StringBuilder 512
      [TextInputSmoke]::GetWindowText($hWnd, $text, 512) | Out-Null
      if ($text.ToString().Contains('host & connect')) {
        $script:found = $hWnd
        return $false
      }
    }
    return $true
  }
  [TextInputSmoke]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
  if ($script:found -eq [IntPtr]::Zero) { throw 'app window not found' }

  [TextInputSmoke]::ShowWindow($script:found, 9) | Out-Null
  [TextInputSmoke]::SetWindowPos($script:found, [IntPtr](-1), 0, 0, 0, 0, 0x11) | Out-Null
  [TextInputSmoke]::SetForegroundWindow($script:found) | Out-Null
  Start-Sleep -Milliseconds 1500

  # Center of R_ADDRESS = [0.545, 0.245, 0.39, 0.065]
  Click-ClientPoint $script:found (0.545 + 0.39 / 2) (0.245 + 0.065 / 2)
  [System.Windows.Forms.SendKeys]::SendWait('123456789')
  Start-Sleep -Milliseconds 400
  # Clear it, then paste via Ctrl+V to verify the crate's clipboard support.
  [System.Windows.Forms.SendKeys]::SendWait('{BACKSPACE 9}')
  Start-Sleep -Milliseconds 200
  Set-Clipboard -Value '10.20.30.40:1234'
  [System.Windows.Forms.SendKeys]::SendWait('^v')
  Start-Sleep -Milliseconds 400

  # Center of R_TOKEN = [0.545, 0.345, 0.39, 0.065]
  Click-ClientPoint $script:found (0.545 + 0.39 / 2) (0.345 + 0.065 / 2)
  [System.Windows.Forms.SendKeys]::SendWait('abcdef0123456789')
  Start-Sleep -Milliseconds 400
  Write-Host 'TYPED address via backspace+paste and token via keyboard'

  $deadline = (Get-Date).AddSeconds(20)
  while ((Get-Date) -lt $deadline -and -not (Test-Path $shot)) { Start-Sleep -Milliseconds 300 }
  if (-not (Test-Path $shot)) { throw 'screenshot not produced' }
  Write-Host "SHOT=$shot $((Get-Item $shot).Length) bytes"
}
finally {
  Stop-Process -Id $gui.Id -Force -ErrorAction SilentlyContinue
  Start-Sleep -Milliseconds 400
  Write-Host '--- gui.err tail ---'
  Get-Content (Join-Path $dir 'gui.err') -Tail 10 -ErrorAction SilentlyContinue
}
