$ErrorActionPreference = 'Stop'

$executable = [IO.Path]::GetFullPath($env:WX_MANAGE_EXE)
$dataDir = [IO.Path]::GetFullPath($env:WX_MANAGE_DATA)
$installDir = Join-Path $env:LOCALAPPDATA 'wx-cli'
if ((Split-Path $dataDir -Leaf) -ne '.wx-cli') {
    throw "Invalid wx-cli data directory: $dataDir"
}

$parent = Get-Process -Id ([int]$env:WX_MANAGE_PID) -ErrorAction SilentlyContinue
if ($parent -and $parent.Path -eq $executable) {
    Wait-Process -InputObject $parent -Timeout 30
}

function Remove-WxItem($item) {
    $isLink = ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0
    if ($item.PSIsContainer) {
        if (-not $isLink) {
            Get-ChildItem -LiteralPath $item.FullName -Force | ForEach-Object { Remove-WxItem $_ }
        }
        [IO.Directory]::Delete($item.FullName, $false)
    } else {
        if (-not $isLink -and $item.IsReadOnly) {
            $item.IsReadOnly = $false
        }
        [IO.File]::Delete($item.FullName)
    }
}

foreach ($path in @($dataDir, $installDir)) {
    $directory = Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
    if ($directory) {
        if (-not $directory.PSIsContainer) {
            throw "Expected a wx-cli directory at $path."
        }
        Remove-WxItem $directory
    }
}
[IO.File]::Delete($executable)

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$newPath = ($userPath -split ';' | Where-Object {
    [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') -ne $installDir.TrimEnd('\')
}) -join ';'
if ($newPath -ne $userPath) {
    [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
}

Write-Host 'wx-cli was uninstalled and its local data was removed.'
