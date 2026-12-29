# Installs the installer in target\release-files with both choices, checks
# that CenterSearch is there and its service answers, updates it, changes the
# choice and removes it. Only for an account without CenterSearch, as an
# administrator who is not asked to confirm.
$ErrorActionPreference = 'Stop'
$app = "$env:LOCALAPPDATA\Programs\CenterSearch"
$data = "$env:LOCALAPPDATA\CenterSearch"
$own = "$env:APPDATA\CenterSearch"
$access = "$env:ProgramFiles\CenterSearch Access"
foreach ($there in $app, $data, $own, $access, "$env:ProgramFiles\CenterSearch") {
    if (Test-Path $there) { throw "CenterSearch is on this computer already: $there" }
}
$setup = Get-ChildItem target\release-files\*.exe
if (@($setup).Count -ne 1) { throw 'not one installer in target\release-files' }

# The exit code of the installer; it says no more than its log.
function Start-Setup([string]$Options) {
    $all = "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /LOG=target\setup.log $Options"
    # Not -Wait: it waits for the service started by the installer too.
    $run = Start-Process $setup.FullName $all -PassThru
    $null = $run.Handle
    $run.WaitForExit()
    $run.ExitCode
}
function Install([string]$Rights, [string]$Options = '') {
    $code = Start-Setup "/RIGHTS=$Rights $Options"
    if ($code -ne 0) { Get-Content target\setup.log -Tail 40; throw "the installer ended with $code" }
    Test-Answer
    $choice = & "$app\centersearch-service.exe" choice
    if ($choice -ne "$Rights-rights") { throw "installed with $choice" }
}
# 2: a service runs and lets this account search.
function Test-Answer {
    foreach ($try in 1..30) {
        & "$app\centersearch-service.exe" check
        if ($LASTEXITCODE -eq 2) { return }
        Start-Sleep 1
    }
    throw 'the service does not answer'
}
function Remove-App {
    Start-Process "$app\unins000.exe" '/VERYSILENT /SUPPRESSMSGBOXES /NORESTART' -Wait
    # The uninstaller goes on in a copy of itself.
    foreach ($try in 1..60) { if (-not (Test-Path $app)) { break }; Start-Sleep 1 }
    if (Test-Path $app) { throw "$app is still there" }
    if (Test-Path $access) { throw 'the access service is still there' }
    if (Get-Service 'CenterSearch Access' -ErrorAction SilentlyContinue) { throw 'the access service is still registered' }
}

Install user
foreach ($file in 'centersearch-tray.exe', 'centersearch-access.exe', 'preview\centersearch-preview.exe',
    'preview\pdfium.dll', 'preview\avcodec-62.dll', 'vcruntime140.dll', 'preview\vcruntime140.dll',
    'plugins\ocr.csplugin', 'plugins\documents.csplugin', 'licenses\CREDITS.md', 'licenses\rust-libraries.txt') {
    if (-not (Test-Path "$app\$file")) { throw "$file is missing" }
}
if (Test-Path $access) { throw 'the access service is there with user rights' }
Install user
'installed and updated with user rights'

New-Item -ItemType Directory -Force $own | Out-Null
foreach ($file in 'searches.toml', 'my.key') { Set-Content "$own\$file" '' }
if ((Start-Setup '/RIGHTS=administrator') -eq 0) { throw 'the index went without a yes' }
Install administrator '/DELETEINDEX=yes'
if ((Get-Service 'CenterSearch Access').Status -ne 'Running') { throw 'the access service does not run' }
if (-not (Test-Path "$own\searches.toml")) { throw 'the saved searches are gone' }
Install administrator
'changed to administrator rights and updated'

Remove-App
if (-not (Test-Path $data)) { throw 'the index was deleted without a question' }
'removed, and the index kept'

# What "Yes" in the uninstaller runs. Of this account's files only the
# window's own go.
Install user '/DELETEINDEX=yes'
& "$app\centersearch-service.exe" uninstall --all
if ($LASTEXITCODE -ne 0) { throw 'not everything was deleted' }
if (Test-Path $data) { throw "$data is still there" }
$left = (Get-ChildItem $own).Name
if ($left -ne 'my.key') { throw "in the settings folder: $left" }
Remove-Item $own -Recurse
Remove-App
if (Test-Path $data) { throw "$data is there again" }
'removed with everything'
$global:LASTEXITCODE = 0
