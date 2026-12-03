[CmdletBinding(DefaultParameterSetName = 'Release')]
param(
    [Parameter(ParameterSetName = 'Release')]
    [ValidatePattern('^[A-Za-z0-9-]+/[A-Za-z0-9_.-]+$')]
    [string]$Repository = 'wianger/wx-cli',

    [Parameter(Mandatory, ParameterSetName = 'Local')]
    [string]$BinaryPath,

    [string]$InstallDir,
    [switch]$NoPath,
    [Parameter(DontShow)] [string]$UpdateExecutable,
    [Parameter(DontShow)] [int]$ParentProcessId,
    [Parameter(DontShow)] [string]$CurrentVersion
)

$ErrorActionPreference = 'Stop'
$assetName = 'wx-windows-x86_64.exe'
if ($env:OS -ne 'Windows_NT' -or [Runtime.InteropServices.RuntimeInformation]::OSArchitecture -ne 'X64') {
    throw 'This installer requires Windows x64.'
}

if ($UpdateExecutable) {
    $InstallDir = [IO.Path]::GetDirectoryName($UpdateExecutable)
} elseif (-not $InstallDir) {
    $InstallDir = Join-Path $env:LOCALAPPDATA 'wx-cli'
    $localBin = Join-Path $env:USERPROFILE '.local\bin'
    $currentWx = Get-Command wx.exe -CommandType Application -ErrorAction SilentlyContinue
    if ($currentWx -and $currentWx.Source -eq (Join-Path $localBin 'wx.exe')) {
        $InstallDir = $localBin
    }
}

$releasePage = "https://github.com/$Repository/releases/latest"
$release = $null
$asset = $null
if (-not $BinaryPath) {
    $gh = Get-Command gh -CommandType Application -ErrorAction SilentlyContinue
    if ($gh) {
        $releaseJson = & $gh.Source api --hostname github.com "repos/$Repository/releases/latest" 2>$null
        if ($LASTEXITCODE -eq 0) {
            $release = $releaseJson | ConvertFrom-Json
        }
    }
    $authenticated = $null -ne $release
    if (-not $authenticated) {
        try {
            $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repository/releases/latest"
        } catch {
            throw "Cannot access the latest release. Download $assetName from $releasePage and run this script with -BinaryPath, or use an authenticated GitHub CLI."
        }
    }
    $asset = $release.assets | Where-Object name -eq $assetName | Select-Object -First 1
    if (-not $asset) {
        throw "Release $($release.tag_name) has no $assetName. See $releasePage."
    }
    if ($CurrentVersion -and $release.tag_name -match '^v([0-9]+\.[0-9]+\.[0-9]+)$' -and [version]$Matches[1] -le [version]$CurrentVersion) {
        Write-Host "wx $CurrentVersion is already up to date."
        return
    }
}

$InstallDir = (New-Item -ItemType Directory -Path $InstallDir -Force).FullName
$destination = Join-Path $InstallDir 'wx.exe'
if ($UpdateExecutable) {
    $destination = $UpdateExecutable
}
$stagedBinary = Join-Path $InstallDir ('.wx-' + [guid]::NewGuid().ToString('N') + '.exe')
try {
    if ($BinaryPath) {
        Copy-Item -LiteralPath $BinaryPath -Destination $stagedBinary
    } elseif ($authenticated) {
        & $gh.Source release download $release.tag_name --repo $Repository --pattern $assetName --output $stagedBinary
        if ($LASTEXITCODE -ne 0) {
            throw "Cannot download $assetName from $releasePage."
        }
    } else {
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $stagedBinary -UseBasicParsing
    }

    if ($asset.digest -match '^sha256:([0-9a-f]{64})$') {
        $expectedHash = $Matches[1]
        if ((Get-FileHash -LiteralPath $stagedBinary -Algorithm SHA256).Hash -ne $expectedHash) {
            throw "SHA-256 verification failed for $assetName."
        }
    }

    $version = & $stagedBinary --version
    if ($LASTEXITCODE -ne 0 -or $version -notmatch '^wx \S+$') {
        throw 'The downloaded binary did not report a wx version.'
    }

    if ($UpdateExecutable) {
        $parent = Get-Process -Id $ParentProcessId -ErrorAction SilentlyContinue
        if ($parent -and $parent.Path -eq $destination) {
            Wait-Process -InputObject $parent -Timeout 30
        }
    }

    if ([IO.File]::Exists($destination)) {
        $processName = [IO.Path]::GetFileNameWithoutExtension($destination)
        $running = Get-Process -Name $processName -ErrorAction SilentlyContinue | Where-Object Path -eq $destination
        if ($running) {
            & $destination daemon stop
            if ($LASTEXITCODE -ne 0) {
                throw 'Unable to stop the wx daemon before replacing the executable.'
            }
        }
        [IO.File]::Replace($stagedBinary, $destination, [NullString]::Value)
    } else {
        [IO.File]::Move($stagedBinary, $destination)
    }
} finally {
    if (Test-Path -LiteralPath $stagedBinary) {
        Remove-Item -LiteralPath $stagedBinary
    }
}

if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $userEntries = $userPath -split ';' | ForEach-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') }
    if ($userEntries -notcontains $InstallDir.TrimEnd('\')) {
        [Environment]::SetEnvironmentVariable('Path', "$InstallDir;$userPath".TrimEnd(';'), 'User')
    }
    $processEntries = $env:Path -split ';' | ForEach-Object { $_.TrimEnd('\') }
    if ($processEntries -notcontains $InstallDir.TrimEnd('\')) {
        $env:Path = "$InstallDir;$env:Path"
    }
}

Write-Host "$version installed at $destination"
