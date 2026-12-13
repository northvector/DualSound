# Builds the DualSound Xbox Game Bar widget into a signed MSIX:
#   gamebar\dist\DualSound-Widget.msix  (+ DualSound-Widget.cer, install.ps1)
#
# Needs the Visual Studio C++ Build Tools (x64, with the "store"/UWP CRT libraries) and the
# Windows 10/11 SDK. No Visual Studio UWP workload: the UI is built in code and the package
# is assembled with makeappx. The Game Bar SDK NuGet package is downloaded on first build.
#
# Signing uses a self-signed "CN=Northvector" certificate created in your user certificate
# store on first build (thumbprint cached in gamebar\.build\cert.thumbprint). Pass
# -Thumbprint to sign with a different certificate whose subject is CN=Northvector.
param(
    [string]$Thumbprint = '',
    [string]$SdkVersion = '7.3.2607010'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = Split-Path -Parent $root
$work = Join-Path $root '.build'
$dist = Join-Path $root 'dist'
$layout = Join-Path $work 'layout'
New-Item -ItemType Directory -Force $work, $dist | Out-Null

# Version from Cargo.toml (MSIX wants four parts).
$cargoVersion = (Select-String -Path (Join-Path $repo 'Cargo.toml') -Pattern '^version = "([0-9.]+)').Matches[0].Groups[1].Value
$version = (($cargoVersion.Split('.') + @('0', '0', '0', '0'))[0..3]) -join '.'
Write-Host "DualSound widget $version"

# --- Toolchain -------------------------------------------------------------------------
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vs) { throw 'Visual Studio C++ Build Tools (x64) not found.' }
$kits = "${env:ProgramFiles(x86)}\Windows Kits\10"
$winsdk = (Get-ChildItem "$kits\bin" -Directory | Where-Object { $_.Name -match '^10\.' -and (Test-Path "$($_.FullName)\x64\makeappx.exe") } |
    Sort-Object { [version]$_.Name } | Select-Object -Last 1).Name
if (-not $winsdk) { throw 'Windows SDK not found.' }
$bin = "$kits\bin\$winsdk\x64"

# Load the x64 "store" (UWP) compiler environment.
$envDump = cmd /c "`"$vs\VC\Auxiliary\Build\vcvarsall.bat`" x64 store $winsdk >nul && set"
foreach ($line in $envDump) {
    if ($line -match '^([^=]+)=(.*)$') { Set-Item "env:$($Matches[1])" $Matches[2] }
}

# --- Game Bar SDK ----------------------------------------------------------------------
$sdkDir = Join-Path $work "Microsoft.Gaming.XboxGameBar.$SdkVersion"
if (-not (Test-Path "$sdkDir\lib\uap10.0\Microsoft.Gaming.XboxGameBar.winmd")) {
    $zip = Join-Path $work "gamebar-sdk-$SdkVersion.zip"
    $url = "https://api.nuget.org/v3-flatcontainer/microsoft.gaming.xboxgamebar/$SdkVersion/microsoft.gaming.xboxgamebar.$SdkVersion.nupkg"
    Write-Host "Downloading Game Bar SDK $SdkVersion from nuget.org"
    Invoke-WebRequest -UseBasicParsing $url -OutFile $zip
    if (Test-Path $sdkDir) { Remove-Item -Recurse -Force $sdkDir }
    Expand-Archive $zip $sdkDir
}
$gbWinmd = "$sdkDir\lib\uap10.0\Microsoft.Gaming.XboxGameBar.winmd"
$gbPrivate = "$sdkDir\private\Microsoft.Gaming.XboxGameBar.Private.winmd"
$gbDll = "$sdkDir\runtimes\win10-x64\native\Microsoft.Gaming.XboxGameBar.dll"

# --- Compile -----------------------------------------------------------------------------
$gen = Join-Path $work 'gen'
& "$bin\cppwinrt.exe" -in $gbWinmd -ref sdk -ref $gbPrivate -out $gen
if ($LASTEXITCODE) { throw 'cppwinrt failed' }

if (Test-Path $layout) { Remove-Item -Recurse -Force $layout }
New-Item -ItemType Directory -Force $layout, "$layout\Assets", "$layout\GameBar" | Out-Null
$obj = Join-Path $work 'obj'
New-Item -ItemType Directory -Force $obj | Out-Null

& cl.exe /nologo /std:c++20 /EHsc /O2 /MD /permissive- /bigobj /utf-8 /W3 `
    /DWINAPI_FAMILY=WINAPI_FAMILY_APP /D_UNICODE /DUNICODE /DNDEBUG `
    /I"$gen" "/Fo$obj\\" (Join-Path $root 'src\App.cpp') `
    /link /APPCONTAINER /SUBSYSTEM:WINDOWS /DYNAMICBASE /NXCOMPAT /MANIFEST:NO `
    WindowsApp.lib "/OUT:$layout\DualSoundWidget.exe"
if ($LASTEXITCODE) { throw 'compile failed' }

# --- Package layout ---------------------------------------------------------------------
Copy-Item $gbDll, $gbWinmd, $gbPrivate $layout

Add-Type -AssemblyName System.Drawing
$icon = [System.Drawing.Image]::FromFile((Join-Path $repo 'assets\icon.png'))
function Save-Png([int]$size, [string]$path) {
    $bmp = New-Object System.Drawing.Bitmap $size, $size
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.InterpolationMode = 'HighQualityBicubic'
    $g.PixelOffsetMode = 'HighQuality'
    $g.DrawImage($icon, 0, 0, $size, $size)
    $g.Dispose()
    $bmp.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}
Save-Png 150 "$layout\Assets\Square150x150Logo.png"
Save-Png 44 "$layout\Assets\Square44x44Logo.png"
Save-Png 50 "$layout\Assets\StoreLogo.png"
Save-Png 64 "$layout\GameBar\icon.png"
$icon.Dispose()

# Activatable classes of the Game Bar SDK, read from its generated projection.
$classes = foreach ($h in Get-ChildItem "$gen\winrt\impl" -Filter 'Microsoft.Gaming.*.2.h') {
    $ns = $h.Name -replace '\.2\.h$', ''
    Select-String -Path $h.FullName -Pattern 'struct WINRT_IMPL_EMPTY_BASES (\w+) :' | ForEach-Object {
        "        <ActivatableClass ActivatableClassId=`"$ns.$($_.Matches[0].Groups[1].Value)`" ThreadingModel=`"both`" />"
    }
}
# The proxy/stub registration the SDK asks every widget to add (copied from its readme).
$readme = Get-Content "$sdkDir\readme.txt" -Raw
$proxy = [regex]::Match($readme, '(?s)<Extension Category="windows\.activatableClass\.proxyStub">.*?</Extension>').Value
if (-not $proxy) { throw 'proxyStub block not found in the Game Bar SDK readme' }
# Two interfaces in the readme share one IID; a manifest may list an IID only once.
$seen = @{}
$proxy = ($proxy -split "`r?`n" | Where-Object {
    if ($_ -match 'InterfaceId="([^"]+)"') { $id = $Matches[1].ToUpper(); if ($seen[$id]) { return $false }; $seen[$id] = $true }
    $true
}) -join "`r`n"

$manifest = (Get-Content (Join-Path $root 'Package.appxmanifest') -Raw).
    Replace('$VERSION$', $version).
    Replace('$GAMEBAR_CLASSES$', ($classes -join "`r`n")).
    Replace('$GAMEBAR_PROXYSTUB$', "    $proxy")
[System.IO.File]::WriteAllText("$layout\AppxManifest.xml", $manifest, (New-Object System.Text.UTF8Encoding $false))

# --- Resources, package, signature -------------------------------------------------------
Push-Location $work
try {
    & "$bin\makepri.exe" createconfig /cf priconfig.xml /dq en-US /o | Out-Null
    & "$bin\makepri.exe" new /pr $layout /cf priconfig.xml /mn "$layout\AppxManifest.xml" /of "$layout\resources.pri" /o | Out-Null
    if ($LASTEXITCODE) { throw 'makepri failed' }
} finally { Pop-Location }

$msix = Join-Path $dist 'DualSound-Widget.msix'
& "$bin\makeappx.exe" pack /d $layout /p $msix /o | Out-Null
if ($LASTEXITCODE) { throw 'makeappx failed' }

$thumbFile = Join-Path $work 'cert.thumbprint'
if (-not $Thumbprint -and (Test-Path $thumbFile)) {
    $Thumbprint = (Get-Content $thumbFile).Trim()
    if (-not (Test-Path "Cert:\CurrentUser\My\$Thumbprint")) { $Thumbprint = '' }
}
if (-not $Thumbprint) {
    Write-Host 'Creating a self-signed CN=Northvector code signing certificate (CurrentUser\My)'
    $cert = New-SelfSignedCertificate -Type Custom -Subject 'CN=Northvector' -KeyUsage DigitalSignature `
        -FriendlyName 'DualSound widget signing (self-signed)' -CertStoreLocation 'Cert:\CurrentUser\My' `
        -NotAfter (Get-Date).AddYears(5) `
        -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
    $Thumbprint = $cert.Thumbprint
    Set-Content $thumbFile $Thumbprint
}
& "$bin\signtool.exe" sign /q /fd SHA256 /sha1 $Thumbprint /s My $msix
if ($LASTEXITCODE) { throw 'signtool failed' }
Export-Certificate -Cert "Cert:\CurrentUser\My\$Thumbprint" -FilePath (Join-Path $dist 'DualSound-Widget.cer') | Out-Null
Copy-Item (Join-Path $root 'install.ps1') $dist -Force

Write-Host "Built $msix"
