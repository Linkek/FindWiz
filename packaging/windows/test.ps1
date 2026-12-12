[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $OutputDir,
    [switch] $PortableOnly
)

$ErrorActionPreference = 'Stop'
$out = (Resolve-Path -LiteralPath $OutputDir).Path
$smoke = Join-Path $PSScriptRoot '../test-cli.py'
$installDir = Join-Path $env:LOCALAPPDATA 'Programs/FindWiz'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'FindWiz.lnk'
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$runKey = 'HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run'
$appId = 'io.github.linkek.findwiz'
$scratch = [IO.Directory]::CreateTempSubdirectory('findwiz-package-')
$installed = $false

function Assert-PackagedCli([string] $Directory) {
    foreach ($command in 'findwiz-cli.exe', 'fwz.exe') {
        & python $smoke (Join-Path $Directory $command) $Version
        if ($LASTEXITCODE -ne 0) { throw "Packaged $command smoke test failed." }
    }

    $stream = [IO.File]::OpenRead((Join-Path $Directory 'findwiz.exe'))
    $reader = [IO.BinaryReader]::new($stream)
    try {
        $stream.Position = 0x3c
        $pe = $reader.ReadInt32()
        $stream.Position = $pe
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw 'The packaged GUI must be an x64 Windows PE executable.'
        }
        $stream.Position = $pe + 24 + 68
        if ($reader.ReadUInt16() -ne 2) { throw 'The packaged desktop app must use the Windows GUI subsystem.' }
    } finally {
        $reader.Dispose()
    }
}

function Get-StartupState([string] $Action) {
    $result = & (Join-Path $installDir 'findwiz-cli.exe') --json startup $Action
    if ($LASTEXITCODE -ne 0) { throw "Packaged CLI startup $Action failed." }
    return ($result | ConvertFrom-Json).enabled
}

try {
    Expand-Archive -LiteralPath (Join-Path $out 'findwiz-windows-x64-portable.zip') -DestinationPath $scratch
    Assert-PackagedCli $scratch
    if ($PortableOnly) { return }
    if ((Test-Path -LiteralPath $installDir) -or (Test-Path -LiteralPath $shortcut) -or
        ($null -ne [Microsoft.Win32.Registry]::GetValue($runKey, $appId, $null))) {
        throw 'Run the installation smoke test in a disposable profile with no FindWiz installation.'
    }

    $setup = Join-Path $out 'findwiz-windows-x64-setup.exe'
    $arguments = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')
    $installed = $true
    foreach ($attempt in 1, 2) {
        $process = Start-Process -FilePath $setup -ArgumentList $arguments -WindowStyle Hidden -Wait -PassThru
        if ($process.ExitCode -ne 0) { throw "Setup exited with status $($process.ExitCode)." }
        Assert-PackagedCli $installDir
        if (-not (Test-Path -LiteralPath $shortcut -PathType Leaf)) { throw 'The Start menu shortcut is missing.' }
        $wsh = New-Object -ComObject 'WScript.Shell'
        if ($wsh.CreateShortcut($shortcut).TargetPath -ne (Join-Path $installDir 'findwiz.exe')) {
            throw 'The Start menu shortcut does not launch the installed FindWiz.'
        }
        $pathEntries = [Environment]::GetEnvironmentVariable('Path', 'User') -split ';'
        if (@($pathEntries | Where-Object { $_ -eq $installDir }).Count -ne 1) {
            throw 'Setup must add a single FindWiz entry to the current user PATH.'
        }
    }
    Write-Output 'Installed and reinstalled the current-user setup, Start menu link, and CLI PATH entry.'

    if ((Get-StartupState status) -or -not (Get-StartupState enable) -or -not (Get-StartupState status)) {
        throw 'Enabling FindWiz sign-in startup must register it for the current user.'
    }
    $expectedCommand = '"' + (Join-Path $installDir 'findwiz.exe') + '" --background'
    if ([Microsoft.Win32.Registry]::GetValue($runKey, $appId, $null) -ne $expectedCommand) {
        throw 'The Windows startup entry must launch the installed FindWiz in background mode.'
    }
    if ((Get-StartupState disable) -or (Get-StartupState status) -or
        ($null -ne [Microsoft.Win32.Registry]::GetValue($runKey, $appId, $null))) {
        throw 'Disabling FindWiz sign-in startup must remove its current-user entry.'
    }
    if (-not (Get-StartupState enable)) { throw 'Could not restore the startup entry for the uninstall test.' }
    Write-Output 'Verified installed CLI registration and removal of the current-user startup entry.'
} finally {
    if ($installed) {
        $uninstaller = Join-Path $installDir 'unins000.exe'
        if (Test-Path -LiteralPath $uninstaller -PathType Leaf) {
            $removed = Start-Process -FilePath $uninstaller -ArgumentList $arguments -WindowStyle Hidden -Wait -PassThru
            if ($removed.ExitCode -ne 0) { throw "Uninstaller exited with status $($removed.ExitCode)." }
            if ((Test-Path -LiteralPath (Join-Path $installDir 'findwiz.exe')) -or
                (Test-Path -LiteralPath $shortcut) -or
                ($null -ne [Microsoft.Win32.Registry]::GetValue($runKey, $appId, $null)) -or
                ([Environment]::GetEnvironmentVariable('Path', 'User') -ne $userPath)) {
                throw 'Uninstall must remove FindWiz, its Start menu and startup entries, and only its PATH entry.'
            }
        }
    }
    $scratch.Delete($true)
}
