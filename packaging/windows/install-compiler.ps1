param([Parameter(Mandatory)] [string] $Destination)

$ErrorActionPreference = 'Stop'
$directory = New-Item -ItemType Directory -Force -Path $Destination
$compiler = Join-Path $directory 'ISCC.exe'
if (Test-Path -LiteralPath $compiler -PathType Leaf) { return $compiler }

$source = 'https://github.com/jrsoftware/issrc/releases/download/is-6_7_4/innosetup-6.7.4.exe'
$digest = 'a549929319f9120716677c685535ca4671e4b937b5fdc87e2585f32d8eb30e8c'
$installer = Join-Path $directory 'innosetup-6.7.4.exe'
Invoke-WebRequest -UseBasicParsing -Uri $source -OutFile $installer
if ((Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash -ne $digest) {
    throw 'The downloaded Inno Setup compiler failed SHA-256 verification.'
}

$process = Start-Process -FilePath $installer -ArgumentList @(
    '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', "/DIR=`"$($directory.FullName)`""
) -WindowStyle Hidden -Wait -PassThru
if ($process.ExitCode -ne 0 -or !(Test-Path -LiteralPath $compiler -PathType Leaf)) {
    throw "Inno Setup compiler installation failed with status $($process.ExitCode)."
}
return $compiler
