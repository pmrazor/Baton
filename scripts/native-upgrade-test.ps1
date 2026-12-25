# Installs an old Baton (the Tauri app, 0.2.x), then the shipping edition over it the way the old app's updater
# does, and checks that one app is left. For a throwaway Windows machine (CI): it changes the current user's
# installed programs. The app itself is never started: the updater's /R (restart) is left out.
#
#   pwsh scripts/native-upgrade-test.ps1 -Old <old setup.exe> -New <new setup.exe> -Version 0.3.0
param(
    [Parameter(Mandatory)] [string] $Old,
    [Parameter(Mandatory)] [string] $New,
    [Parameter(Mandatory)] [string] $Version
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$dir = Join-Path $env:LOCALAPPDATA 'Baton'
$exe = Join-Path $dir 'baton.exe'

function Expect([string] $What, $Actual, $Expected) {
    if ("$Actual" -ne "$Expected") { throw "${What}: expected '$Expected', got '$Actual'" }
    Write-Host "ok: $What = $Actual"
}

function Invoke-Setup([string] $File, [string[]] $Arguments) {
    Write-Host "== $(Split-Path $File -Leaf) $Arguments"
    $process = Start-Process -FilePath (Resolve-Path $File) -ArgumentList $Arguments -PassThru
    $null = $process.Handle # without it ExitCode stays empty
    if (-not $process.WaitForExit(300000)) {
        $process.Kill()
        throw "$File did not finish within 5 minutes"
    }
    Expect 'exit code' $process.ExitCode 0
}

# Every program called Baton in "Installed apps", for this user and for all users.
function Get-Installed {
    $roots = 'HKCU:\Software', 'HKLM:\Software', 'HKLM:\Software\WOW6432Node'
    foreach ($root in $roots) {
        Get-ChildItem "$root\Microsoft\Windows\CurrentVersion\Uninstall" -ErrorAction SilentlyContinue |
            Where-Object { "$($_.GetValue('DisplayName'))" -like 'Baton*' }
    }
}

function Get-Links([string[]] $Folders) {
    foreach ($folder in $Folders) {
        Get-ChildItem ([Environment]::GetFolderPath($folder)) -Recurse -Filter 'Baton*.lnk' -ErrorAction SilentlyContinue
    }
}

function Test-Install([string] $Expected) {
    $installed = @(Get-Installed)
    Expect 'uninstall entries' $installed.Count 1
    Expect 'uninstall key' $installed[0].Name 'HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Uninstall\Baton'
    Expect 'installed version' $installed[0].GetValue('DisplayVersion') $Expected
    Expect 'install folder' $installed[0].GetValue('InstallLocation').Trim('"') $dir

    $info = (Get-Item $exe).VersionInfo
    Expect 'product name' $info.ProductName 'Baton'
    Expect 'product version' $info.ProductVersion $Expected
    Expect 'programs' ((Get-ChildItem $dir -Filter '*.exe' | Sort-Object Name).Name -join ' ') 'baton.exe uninstall.exe'

    $shell = New-Object -ComObject WScript.Shell
    $places = [ordered]@{
        'Start menu' = @('Programs', 'CommonPrograms')
        'desktop'    = @('DesktopDirectory', 'CommonDesktopDirectory')
    }
    foreach ($place in $places.Keys) {
        $links = @(Get-Links $places[$place])
        $links | ForEach-Object { Write-Host "   $($_.FullName)" }
        Expect "$place shortcuts" $links.Count 1
        Expect "$place shortcut target" $shell.CreateShortcut($links[0].FullName).TargetPath $exe
        $item = (New-Object -ComObject Shell.Application).Namespace($links[0].DirectoryName).ParseName($links[0].Name)
        Expect "$place shortcut app id" $item.ExtendedProperty('System.AppUserModel.ID') 'app.baton.desktop'
    }
    if (Get-Process baton -ErrorAction SilentlyContinue) { throw 'the installer started the app' }
}

Invoke-Setup $Old '/S'
Test-Install (Get-Item $Old).VersionInfo.ProductVersion.Trim()

# What tauri-plugin-updater runs, without /R.
Invoke-Setup $New '/P', '/UPDATE', '/ARGS'
Test-Install $Version

# The next update, by the native app's own updater (cargo-packager-updater), again without /R.
Invoke-Setup $New '/P'
Test-Install $Version

# Uninstalling leaves nothing behind. The uninstaller goes on in a copy of itself, so wait for the result.
Invoke-Setup (Join-Path $dir 'uninstall.exe') '/S'
$deadline = (Get-Date).AddMinutes(1)
do {
    Start-Sleep -Seconds 1
    $left = @(Get-Installed) + @(Get-Links 'Programs', 'DesktopDirectory') + @(Get-Item $exe -ErrorAction SilentlyContinue)
} while ($left.Count -and (Get-Date) -lt $deadline)
Expect 'left after uninstalling' ($left -join ', ') ''

Write-Host "windows: Baton $Version replaces the old app"
