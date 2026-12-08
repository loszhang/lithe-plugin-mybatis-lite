# 生成自定义插件源所需的 lithe-plugin-index.json
# 用法：pwsh -File scripts/make-index.ps1 -RepoUrl https://github.com/<你的用户名>/lithe-plugin-mybatis-lite
# 前置：已在仓库发布正式 Release，资产为 dist/<version>/mybatis-lite-<version>-windows-x64.zip
param(
    [Parameter(Mandatory = $true)][string]$RepoUrl,
    [string]$Tag,
    [string]$Branch = "main"
)
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$manifest = Get-Content "$root/plugin.json" -Raw | ConvertFrom-Json
$version = $manifest.version
$zip = Join-Path $root "dist/$version/mybatis-lite-$version-windows-x64.zip"
if (-not (Test-Path $zip)) { throw "找不到插件包：$zip，请先运行 package.ps1" }

$repo = $RepoUrl.TrimEnd('/')
if (-not $Tag) { $Tag = "v$version" }
$sha = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
$download = "$repo/releases/download/$Tag/mybatis-lite-$version-windows-x64.zip"

# 插件列表图标：索引只接受 raw.githubusercontent.com 直链，所以从仓库地址推出来。
$iconUrl = $null
$iconPath = Join-Path $root "icon.png"
if (Test-Path $iconPath) {
    if ($repo -match '^https://github\.com/([^/]+)/([^/]+)$') {
        $iconUrl = "https://raw.githubusercontent.com/$($Matches[1])/$($Matches[2])/$Branch/icon.png"
    }
    else {
        Write-Warning "仓库地址不是 https://github.com/<owner>/<repo>，跳过图标"
    }
}

$plugin = [ordered]@{
    id          = $manifest.id
    name        = $manifest.displayName
    author      = $manifest.vendor.displayName
    repository  = $repo
    homepage    = $repo
    description = "轻量 MyBatis 插件：Mapper 接口与 XML statement 之间 gutter 箭头互跳，不依赖 JDK/JDT LS。"
    tags        = @("java", "mybatis", "mapper", "navigation")
    license     = "Apache-2.0"
    versions    = @([ordered]@{
        version          = $version
        pluginAPIVersion = $manifest.pluginAPIVersion
        requires         = $manifest.requires
        releaseDate      = (Get-Date -Format "yyyy-MM-dd")
        downloads        = @([ordered]@{
            platforms   = @("windows-x64")
            downloadURL = $download
            sha256      = $sha
        })
    })
}
if ($iconUrl) { $plugin["icon"] = $iconUrl }

$index = [ordered]@{
    schemaVersion = 0
    plugins       = @($plugin)
}

$json = $index | ConvertTo-Json -Depth 12
$out = Join-Path $root "lithe-plugin-index.json"
[System.IO.File]::WriteAllText($out, $json + "`n", [System.Text.UTF8Encoding]::new($false))
Write-Host "Generated: $out"
Write-Host "Download URL: $download"
Write-Host "SHA256: $sha"
