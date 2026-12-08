# 打包 Lithe 插件：生成 dist/<version>/mybatis-lite-<version>-windows-x64.zip
# 用法：pwsh -File scripts/package.ps1
# 注意：Lithe 宿主会用 ValidatePath 拒绝含反斜杠的 ZIP 条目名，因此必须用
# System.IO.Compression 逐个创建以 "/" 分隔的条目，而不是 Compress-Archive。
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$root = Split-Path -Parent $PSScriptRoot
$manifest = Get-Content "$root/plugin.json" -Raw | ConvertFrom-Json
$version = $manifest.version
$pluginId = $manifest.id
$out = Join-Path $root "dist/$version"
$zip = Join-Path $out "mybatis-lite-$version-windows-x64.zip"
$exe = "$root/target/release/lithe-plugin-mybatis-lite.exe"

New-Item -ItemType Directory -Force -Path $out | Out-Null
if (-not (Test-Path $exe)) {
    Push-Location $root
    cargo build --release
    Pop-Location
}
if (Test-Path $zip) { Remove-Item -Force $zip }

# 契约推荐布局：包内只有一层插件 ID 目录，plugin.json 在其中；宿主解压时会剥掉这层。
$idPrefix = $pluginId + "/"
$archive = [System.IO.Compression.ZipFile]::Open($zip, [System.IO.Compression.ZipArchiveMode]::Create)
try {
    # manifest 的 launch.path 写的是无扩展名 "bin/lithe-plugin-mybatis-lite"，
    # 宿主 Windows 端 ResolveExecutable 按字面找文件，不自动补 .exe。
    # 因此同时放进带 .exe 和无扩展名两份，任一解析方式都能命中。
    foreach ($item in @(
        @{ Src = "$root/plugin.json";  Name = "${idPrefix}plugin.json" },
        @{ Src = $exe;                 Name = "${idPrefix}bin/lithe-plugin-mybatis-lite.exe" },
        @{ Src = $exe;                 Name = "${idPrefix}bin/lithe-plugin-mybatis-lite" },
        @{ Src = "$root/LICENSE";      Name = "${idPrefix}LICENSE" },
        @{ Src = "$root/README.md";    Name = "${idPrefix}README.md" }
    )) {
        if (-not (Test-Path $item.Src)) { continue }
        $entry = $archive.CreateEntry($item.Name, [System.IO.Compression.CompressionLevel]::Optimal)
        $dest = $entry.Open()
        $source = [System.IO.File]::OpenRead($item.Src)
        try { $source.CopyTo($dest) } finally { $source.Dispose(); $dest.Dispose() }
    }
} finally {
    $archive.Dispose()
}

$sha = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host "Packaged: $zip"
Write-Host "SHA256:   $sha"
