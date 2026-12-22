param([string]$Installer='', [string]$OutputDirectory='target/install-qa', [string]$PreviousVersion='1.1.0', [switch]$VerifyProfileUpgrade)
$ErrorActionPreference='Stop'
$root=Split-Path -Parent $PSScriptRoot
$version=(Get-Content "$root/app/tauri.conf.json" | ConvertFrom-Json).version
if($PreviousVersion -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'){
 throw "PreviousVersion must be a stable semantic version (for example 1.1.0): $PreviousVersion"
}
try {$previousParsed=[version]::Parse($PreviousVersion);$currentParsed=[version]::Parse($version)}
catch {throw "Could not compare previous version $PreviousVersion with current version ${version}: $_"}
if($previousParsed -ge $currentParsed){throw "PreviousVersion $PreviousVersion must be older than current version $version"}
if(!$Installer){$target=if($env:CARGO_TARGET_DIR){$env:CARGO_TARGET_DIR}else{Join-Path $root 'target'};$Installer=Join-Path $target "release/bundle/nsis/FinchSpeak_${version}_x64-setup.exe"}
$Installer=(Resolve-Path -LiteralPath $Installer).Path
$uninstallKey='HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\FinchSpeak'
if(Test-Path $uninstallKey){throw 'Existing user FinchSpeak installation: use a clean runner instead'}
if(Get-Process finch-app -ErrorAction SilentlyContinue){throw 'Existing FinchSpeak process: do not disturb it; use a clean runner'}
New-Item -ItemType Directory -Force $OutputDirectory | Out-Null
$work=(Resolve-Path -LiteralPath $OutputDirectory).Path
$install=Join-Path $work ('install-'+[guid]::NewGuid().ToString('N'))
$upgradeProfile=Join-Path $work ('upgrade-profile-'+[guid]::NewGuid().ToString('N'))
$profileStorage='NOT RUN'
$profile=Join-Path $work 'isolated-profile'
New-Item -ItemType Directory -Force $profile | Out-Null
$marker=Join-Path $profile 'preserve-marker.txt'
'isolated upgrade data' | Set-Content $marker
function Install([string]$File){
 $p=Start-Process -FilePath $File -ArgumentList @('/S',"/D=$install") -WindowStyle Hidden -PassThru -Wait
 if($p.ExitCode -ne 0){throw "Installer failed $($p.ExitCode)"}
 if(!(Test-Path "$install/finch-app.exe")){throw 'Installed client missing'}
}
function Uninstall {
 $file=Join-Path $install 'uninstall.exe'
 if(Test-Path $file){$p=Start-Process -FilePath $file -ArgumentList @('/S',"_?=$install") -WindowStyle Hidden -PassThru -Wait;if($p.ExitCode){throw 'Uninstall failed'}}
}
function Smoke([string]$dataDir=$profile) {
 & "$PSScriptRoot/test-client-runtime.ps1" -Executable "$install/finch-app.exe"
 $savedPath=$env:PATH;$savedProfile=$env:FINCHSPEAK_PROFILE_DIR;$savedWebview=$env:WEBVIEW2_USER_DATA_FOLDER
 $p=$null
 try {
  $env:PATH="$env:SystemRoot\System32";$env:FINCHSPEAK_PROFILE_DIR=$dataDir;$env:WEBVIEW2_USER_DATA_FOLDER=Join-Path $dataDir 'webview'
  $p=Start-Process "$install/finch-app.exe" -WorkingDirectory $work -WindowStyle Hidden -PassThru
  Start-Sleep -Seconds 6
  if($p.HasExited){throw "Installed client exited $($p.ExitCode)"}
 }finally{if($p -and !$p.HasExited){Stop-Process -Id $p.Id;$p.WaitForExit()};$env:PATH=$savedPath;$env:FINCHSPEAK_PROFILE_DIR=$savedProfile;$env:WEBVIEW2_USER_DATA_FOLDER=$savedWebview}
}
try {
 Install $Installer
 Smoke
 $freshHash=(Get-FileHash "$install/finch-app.exe").Hash
 $freshDllHash=(Get-FileHash "$install/finch_webrtc.dll").Hash
 foreach($name in @('native-audio-provenance.json','native-audio-dependencies.json','THIRD-PARTY-NOTICES.md','licenses/webrtc-webrtc-PATENTS','licenses/earshot-LICENSE-MIT','licenses/nnnoiseless-COPYING','licenses/opus-COPYING')){if(!(Test-Path (Join-Path $install $name))){throw "Installed resource missing: $name"}}
 if((Get-Item "$install/finch-app.exe").VersionInfo.ProductVersion -ne $version){throw 'Fresh install version mismatch'}
 Uninstall
 $old=Join-Path $work "published-$PreviousVersion"
 New-Item -ItemType Directory -Force $old | Out-Null
 $oldName="FinchSpeak_${PreviousVersion}_x64-setup.exe"
 gh release download "v$PreviousVersion" --repo qwers451/FinchSpeak --pattern $oldName --pattern SHA256SUMS.txt --dir $old --clobber
 if($LASTEXITCODE){throw 'Published old installer download failed'}
 $oldInstaller=Join-Path $old $oldName
 $checksumLines=@(Get-Content "$old/SHA256SUMS.txt" | Where-Object {$_ -match "^[a-fA-F0-9]{64}  $([regex]::Escape($oldName))$"})
 if($checksumLines.Count -ne 1){throw "Published checksum for $oldName is missing or duplicated"}
 $expected=$checksumLines[0].Substring(0,64)
 if((Get-FileHash $oldInstaller).Hash -ne $expected){throw 'Published old installer checksum mismatch'}
 Install $oldInstaller
 if((Get-Item "$install/finch-app.exe").VersionInfo.ProductVersion -ne $PreviousVersion){throw 'Old install version mismatch'}
 if($VerifyProfileUpgrade){
  # Use the same isolated directories for both launches, without requiring a CDP endpoint.
  $web=Join-Path $upgradeProfile 'webview'
  New-Item -ItemType Directory -Force $web | Out-Null
  $known=Join-Path $upgradeProfile 'known_servers.txt'
  $prefs=Join-Path $web 'upgrade-fixture.json'
  $pin=('a1:' * 31)+'a1'
  "old-install-fixture.invalid $pin" | Set-Content $known -Encoding ascii
  '{"input":"QA microphone","hotkey":"Ctrl+F8","queue":["QA"]}' | Set-Content $prefs -Encoding ascii
  $knownHash=(Get-FileHash $known).Hash
  $prefsHash=(Get-FileHash $prefs).Hash
  Smoke $upgradeProfile
  if((Get-FileHash $known).Hash -ne $knownHash -or (Get-FileHash $prefs).Hash -ne $prefsHash){throw 'Old launch changed profile fixtures'}
 }
 # Use the same NSIS update mode as the client, without /R so the runner can
 # inspect the installation before launching it with the isolated profile.
 $registered=(Get-Item -LiteralPath 'HKCU:\Software\FinchSpeak\FinchSpeak').GetValue('')
 if($registered -ne $install){throw 'Update would target the wrong folder'}
 $desktop=Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'FinchSpeak.lnk'
 $programs=Join-Path ([Environment]::GetFolderPath('Programs')) 'FinchSpeak.lnk'
 $shell=New-Object -ComObject WScript.Shell
 $links=@($desktop,$programs) | Where-Object {Test-Path -LiteralPath $_}
 if(!$links){throw 'Previous install did not create a shortcut'}
 # A fresh marker on each link distinguishes preservation from deletion and recreation.
 foreach($link in $links){
  $shortcut=$shell.CreateShortcut($link)
  if($shortcut.TargetPath -ne "$install\finch-app.exe"){throw 'Shortcut points outside the isolated installation'}
  $shortcut.Description='FinchSpeak upgrade fixture'
  $shortcut.Save()
 }
 $upgrade=Start-Process -FilePath $Installer -ArgumentList @('/UPDATE','/P') -WindowStyle Hidden -Wait -PassThru
 if($upgrade.ExitCode -ne 0){throw "In-place update failed $($upgrade.ExitCode)"}
 foreach($link in $links){
  if(!(Test-Path -LiteralPath $link)){throw 'Update removed a shortcut'}
  $shortcut=$shell.CreateShortcut($link)
  if($shortcut.TargetPath -ne "$install\finch-app.exe" -or $shortcut.Description -ne 'FinchSpeak upgrade fixture'){throw 'Update replaced or redirected a shortcut'}
 }
 if($VerifyProfileUpgrade){
  Smoke $upgradeProfile
  if((Get-FileHash $known).Hash -ne $knownHash -or (Get-FileHash $prefs).Hash -ne $prefsHash){throw 'Upgrade changed profile fixtures'}
  $profileStorage='FILES_ONLY'
  Write-Output 'Verified profile files. WebView preference migration was not exercised.'
 }else{Smoke}
 if((Get-FileHash "$install/finch-app.exe").Hash -ne $freshHash -or (Get-FileHash "$install/finch_webrtc.dll").Hash -ne $freshDllHash){throw 'Upgrade differs from fresh installation'}
 if((Get-Content $marker -Raw).Trim() -ne 'isolated upgrade data'){throw 'Upgrade changed isolated profile data'}
 Uninstall
 if(Test-Path "$install/finch-app.exe"){throw 'Uninstall left application binary'}
 if(!(Test-Path $marker)){throw 'Uninstall removed isolated profile data'}
 [pscustomobject]@{fresh_install='PASS';previous_version=$PreviousVersion;upgrade='PASS';shortcuts='PASS';native_runtime='PASS';installed_exe_sha256=$freshHash;installed_dll_sha256=$freshDllHash;isolated_marker_preserved='PASS';profile_storage=$profileStorage;uninstall='PASS';auto_update_ui='NOT RUN: direct installer test'} | ConvertTo-Json | Set-Content "$work/report.json" -Encoding utf8
 Write-Output "PASS fresh installation,$PreviousVersion upgrade,installed runtime,resource hashes,data marker preservation,uninstall"
}finally{Uninstall}
