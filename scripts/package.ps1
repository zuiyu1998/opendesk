param(
    [string]$OutDir = "dist"
)
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

Write-Output "构建 release…"
cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build --release 失败" }

$version = (Select-String -Path "Cargo.toml" -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
$name = "opendesk-$version-win64"
$stage = Join-Path $OutDir $name
Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null

Copy-Item "target\release\opendesk.exe" $stage
Copy-Item "README.md" $stage
Copy-Item "config.example.toml" $stage
New-Item -ItemType Directory -Force (Join-Path $stage "docs") | Out-Null
$docsRoot = (Resolve-Path "docs").Path
$docsDest = Join-Path $stage "docs"
Get-ChildItem "docs" -Recurse -File |
    Where-Object { $_.Name -ne '.git' -and $_.FullName -notmatch '[\\/]\.git[\\/]' } |
    ForEach-Object {
        $relative = $_.FullName.Substring($docsRoot.Length).TrimStart('\', '/')
        $destination = Join-Path $docsDest $relative
        New-Item -ItemType Directory -Force (Split-Path -Parent $destination) | Out-Null
        Copy-Item $_.FullName $destination -Force
    }

$exePath = Join-Path $stage "opendesk.exe"
$hash = (Get-FileHash $exePath -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  opendesk.exe" | Set-Content (Join-Path $stage "SHA256SUMS.txt") -Encoding ascii

$zipPath = Join-Path $OutDir "$name.zip"
Remove-Item $zipPath -Force -ErrorAction SilentlyContinue
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zipPath

$sizeMb = (Get-Item $zipPath).Length / 1MB
Write-Output ""
Write-Output ("发布物: {0}（{1:N1} MB）" -f $zipPath, $sizeMb)
Write-Output "版本: v$version"
Write-Output "SHA256: $hash"
Write-Output "内容: opendesk.exe、README.md、config.example.toml、docs/、SHA256SUMS.txt"
