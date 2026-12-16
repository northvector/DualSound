$ErrorActionPreference = 'Stop'
$setup = Join-Path $PSScriptRoot 'usbip-setup.exe'
Invoke-WebRequest -UseBasicParsing 'https://github.com/vadimgrn/usbip-win2/releases/download/v.0.9.8.1/USBip-0.9.8.1-x64.exe' -OutFile $setup
if ((Get-FileHash $setup).Hash -ne '38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a') {
    Remove-Item -LiteralPath $setup
    throw 'Unexpected USBip installer digest'
}
