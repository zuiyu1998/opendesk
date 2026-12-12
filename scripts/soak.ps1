param(
    [int]$Minutes = 30,
    [string]$Token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
)
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$exe = Join-Path $root "target\release\opendesk.exe"
if (-not (Test-Path $exe)) {
    throw "缺少 $exe，请先运行 cargo build --release"
}

$dataDir = Join-Path $root ".opendesk-soak"
Remove-Item $dataDir -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $dataDir | Out-Null
$env:OPENDESK_HOME = $dataDir

$hostOut = Join-Path $dataDir "host.out.log"
$hostErr = Join-Path $dataDir "host.err.log"
$clientOut = Join-Path $dataDir "client.out.log"
$clientErr = Join-Path $dataDir "client.err.log"
$csvPath = Join-Path $dataDir "host-rss.csv"

Write-Output "启动主机（test-pattern，QUIC 127.0.0.1:47820）..."
$hostProc = Start-Process -FilePath $exe `
    -ArgumentList @("host", "--bind", "127.0.0.1", "--port", "47820", "--test-pattern", "--token", $Token) `
    -RedirectStandardOutput $hostOut -RedirectStandardError $hostErr -WindowStyle Hidden -PassThru
Start-Sleep -Seconds 2

$seconds = $Minutes * 60
Write-Output "启动无头客户端压测 $Minutes 分钟..."
$clientProc = Start-Process -FilePath $exe `
    -ArgumentList @("connect", "127.0.0.1:47820", "--token", $Token, "--headless", "$seconds") `
    -RedirectStandardOutput $clientOut -RedirectStandardError $clientErr -WindowStyle Hidden -PassThru

$started = Get-Date
$samples = New-Object System.Collections.Generic.List[object]
$deadline = $started.AddMinutes($Minutes).AddSeconds(90)
while ((Get-Date) -lt $deadline) {
    $proc = Get-Process -Id $hostProc.Id -ErrorAction SilentlyContinue
    if (-not $proc) { break }
    $samples.Add([pscustomobject]@{
        seconds = [int]((Get-Date) - $started).TotalSeconds
        rss_mb  = [math]::Round($proc.WorkingSet64 / 1MB, 1)
    })
    if ($clientProc.HasExited) { break }
    Start-Sleep -Seconds 15
}

if (-not $clientProc.HasExited) {
    $clientProc.WaitForExit(120000) | Out-Null
}
$clientProc.Refresh()

$hostProc = Get-Process -Id $hostProc.Id -ErrorAction SilentlyContinue
if ($hostProc) {
    $samples.Add([pscustomobject]@{
        seconds = [int]((Get-Date) - $started).TotalSeconds
        rss_mb  = [math]::Round($hostProc.WorkingSet64 / 1MB, 1)
    })
    Stop-Process -Id $hostProc.Id -Force -ErrorAction SilentlyContinue
}
$samples | Export-Csv -Path $csvPath -NoTypeInformation -Encoding UTF8

function Get-Median($values) {
    $sorted = @($values | Sort-Object)
    if ($sorted.Count -eq 0) { return $null }
    return [double]$sorted[[int][math]::Floor($sorted.Count / 2)]
}

$endSeconds = [int]($samples | Select-Object -Last 1).seconds
$earlyValues = @($samples | Where-Object { $_.seconds -ge ($endSeconds * 0.10) -and $_.seconds -le ($endSeconds * 0.35) } | ForEach-Object { [double]$_.rss_mb })
$lateValues = @($samples | Where-Object { $_.seconds -ge ($endSeconds * 0.65) } | ForEach-Object { [double]$_.rss_mb })
$minAll = ($samples | Measure-Object -Property rss_mb -Minimum).Minimum
$maxAll = ($samples | Measure-Object -Property rss_mb -Maximum).Maximum

Write-Output ""
Write-Output "=== 主机 RSS（$($samples.Count) 个采样，CSV: $csvPath） ==="
Write-Output ("主机 RSS 全程 min-max: {0:N1}-{1:N1} MB" -f $minAll, $maxAll)
$early = Get-Median $earlyValues
$late = Get-Median $lateValues
if ($null -ne $early -and $null -ne $late -and $early -gt 0) {
    $drift = ($late - $early) / $early * 100.0
    Write-Output ("主机 RSS 前段/后段中位数: {0:N1} / {1:N1} MB，漂移 {2:N1}%" -f $early, $late, $drift)
    if ($drift -lt 10.0) {
        Write-Output "AC-12 主机内存漂移: 通过 (<10%)"
    } else {
        Write-Output "AC-12 主机内存漂移: 超出 10%"
    }
} else {
    Write-Output "主机 RSS 窗口采样不足"
}

Write-Output ""
Write-Output "=== 客户端压测摘要 ==="
Get-Content $clientOut -ErrorAction SilentlyContinue | Select-Object -Last 6
Write-Output "=== 客户端日志尾部 ==="
Get-Content $clientErr -ErrorAction SilentlyContinue | Select-Object -Last 2
Write-Output "日志目录: $dataDir"
