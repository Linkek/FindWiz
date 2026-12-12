[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $BinaryDir,
    [Parameter(Mandatory)] [string] $NoticesDir,
    [Parameter(Mandatory)] [string] $OutputDir,
    [Parameter(Mandatory)] [string] $Compiler
)

$ErrorActionPreference = 'Stop'
$out = New-Item -ItemType Directory -Force -Path $OutputDir
$binaries = (Resolve-Path -LiteralPath $BinaryDir).Path
$notices = (Resolve-Path -LiteralPath $NoticesDir).Path
$license = Join-Path $PSScriptRoot '../../LICENSE'

& $Compiler "/DVersion=$Version" "/DBinaryDir=$binaries" "/DDistDir=$($out.FullName)" "/DNoticesDir=$notices" (Join-Path $PSScriptRoot 'setup.iss')
if ($LASTEXITCODE -ne 0) { throw "Inno Setup exited with status $LASTEXITCODE." }

$portableFiles = @(
    (Join-Path $binaries 'findwiz.exe')
    (Join-Path $binaries 'findwiz-cli.exe')
    (Join-Path $binaries 'fwz.exe')
    $license
    (Join-Path $notices 'THIRD-PARTY-NOTICES.txt')
    (Join-Path $notices 'COPYRIGHT-library.html')
)
Compress-Archive -LiteralPath $portableFiles -DestinationPath (Join-Path $out 'findwiz-windows-x64-portable.zip') -Force
