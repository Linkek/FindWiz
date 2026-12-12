[CmdletBinding()]
param(
    [ValidatePattern('^v[0-9]+\.[0-9]+\.[0-9]+$')]
    [string] $Version,
    [switch] $Interactive
)

$ErrorActionPreference = 'Stop'
$architecture = $env:PROCESSOR_ARCHITEW6432
if (-not $architecture) { $architecture = $env:PROCESSOR_ARCHITECTURE }
if ($architecture -ne 'AMD64') { throw 'This installer requires x64 Windows.' }

$base = 'https://github.com/Linkek/FindWiz/releases'
$source = if ($Version) { "$base/download/$Version" } else { "$base/latest/download" }
$asset = 'findwiz-windows-x64-setup.exe'
$scratch = [IO.Directory]::CreateDirectory((Join-Path ([IO.Path]::GetTempPath()) "findwiz-$([Guid]::NewGuid())"))

try {
    $ProgressPreference = 'SilentlyContinue'
    $installer = Join-Path $scratch $asset
    $manifest = Join-Path $scratch 'SHA256SUMS'
    Invoke-WebRequest -UseBasicParsing -Uri "$source/SHA256SUMS" -OutFile $manifest
    Invoke-WebRequest -UseBasicParsing -Uri "$source/$asset" -OutFile $installer

    $linePattern = '^([a-fA-F0-9]{64}) [ *]' + [regex]::Escape($asset) + '$'
    $assetHashes = @(
        foreach ($line in [IO.File]::ReadAllLines($manifest)) {
            if ($line -match $linePattern) { $Matches[1] }
        }
    )
    if ($assetHashes.Count -ne 1 -or (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash -ne $assetHashes[0]) {
        throw 'The downloaded FindWiz setup failed SHA-256 verification.'
    }

    if ($Interactive) {
        $process = Start-Process -FilePath $installer -Wait -PassThru
    } else {
        $process = Start-Process -FilePath $installer -ArgumentList @(
            '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART'
        ) -WindowStyle Hidden -Wait -PassThru
    }
    if ($process.ExitCode -ne 0) { throw "FindWiz setup exited with status $($process.ExitCode)." }

    $installDir = Join-Path $env:LOCALAPPDATA 'Programs/FindWiz'
    if (($env:Path -split ';') -notcontains $installDir -and
        (Test-Path -LiteralPath (Join-Path $installDir 'findwiz-cli.exe') -PathType Leaf)) {
        $env:Path += ";$installDir"
    }
    # Releases before the fwz shortcut ship only findwiz-cli.exe.
    $command = if (Test-Path -LiteralPath (Join-Path $installDir 'fwz.exe') -PathType Leaf) { 'fwz' } else { 'findwiz-cli' }
    Write-Output "FindWiz is available in the Start menu. Open a terminal and run $command --help."
} finally {
    $scratch.Delete($true)
}
