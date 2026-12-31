#Requires -Version 5.1
# Exercise a real installer in a clean Windows account. Never capture the runner's desktop.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$Version
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (![Environment]::Is64BitProcess -or $env:OS -ne 'Windows_NT') {
    throw 'Use 64-bit PowerShell on Windows.'
}
$Installer = (Resolve-Path -LiteralPath $Installer).ProviderPath
$local = [Environment]::GetFolderPath('LocalApplicationData')
$install = Join-Path $local 'Programs\Cookie Cutter'
$runtime = Join-Path $local 'ing.ovenl.cookie_cutter'
$config = Join-Path ([Environment]::GetFolderPath('ApplicationData')) 'ing.ovenl.cookie_cutter'
$settingsFile = Join-Path $config 'config.toml'
$cli = Join-Path $install 'cookie-cutter.exe'
$daemon = Join-Path $install 'cookie-cutterd.exe'
$editor = Join-Path $install 'cookie-cutter-editor.exe'
$settings = Join-Path $install 'cookie-cutter-settings.exe'
$gui = Join-Path $install 'cookie_cutter_windows.dll'
$uninstall = Join-Path $install 'Uninstall.exe'
$menu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Cookie Cutter'
$settingsLink = Join-Path ([Environment]::GetFolderPath('Programs')) 'Cookie Cutter Settings.lnk'
$desktop = Join-Path ([Environment]::GetFolderPath('DesktopDirectory')) 'Cookie Cutter.lnk'
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\ing.ovenl.cookie_cutter'
$notificationKey = 'HKCU:\Software\Classes\AppUserModelId\ing.ovenl.cookie_cutter'
$session = (Get-Process -Id $PID).SessionId
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
function Get-SignInCommand {
    [Microsoft.Win32.Registry]::GetValue('HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run', 'Ovenling.CookieCutter', $null)
}

function Wait-Until([scriptblock]$Condition, [string]$Failure) {
    $limit = [DateTime]::UtcNow.AddSeconds(30)
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 200
    } while ([DateTime]::UtcNow -lt $limit)
    throw $Failure
}

function Get-TestDaemon {
    Get-Process -Name cookie-cutterd -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $session -and $_.Path -eq $daemon }
}

function Invoke-Binary([string]$File, [string]$Arguments, [int]$Expected = 0) {
    $info = [Diagnostics.ProcessStartInfo]::new($File, $Arguments)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $proc = [Diagnostics.Process]::Start($info)
    if (!$proc.WaitForExit(90000)) { throw "Timed out running $File $Arguments" }
    if ($proc.ExitCode -ne $Expected) {
        throw "$File $Arguments exited with $($proc.ExitCode), expected $Expected."
    }
}

function Test-BinaryVersion([string]$File) {
    $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($File)
    $fixed = "$($info.FileMajorPart).$($info.FileMinorPart).$($info.FileBuildPart).$($info.FilePrivatePart)"
    if ($info.FileVersion -cne $Version -or $info.ProductVersion -cne $Version -or
        $fixed -ne "$Version.0" -or $info.ProductName -cne 'Cookie Cutter') {
        throw "Unexpected version metadata in $File ($fixed, $($info.ProductVersion))."
    }
}

function Get-CookieStatus {
    $json = & $cli status --json
    if ($LASTEXITCODE -ne 0) { throw 'Status command failed.' }
    ($json -join [Environment]::NewLine) | ConvertFrom-Json
}

function Test-Installation {
    foreach ($file in @($cli, $daemon, $settings, $editor, $gui)) { Test-BinaryVersion $file }
    $registration = Get-ItemProperty -LiteralPath $entry
    if ($registration.InstallLocation -ne $install -or $registration.DisplayVersion -ne $Version -or
        $registration.QuietUninstallString -ne ('"' + $uninstall + '" /S')) {
        throw 'Incorrect per-user installation registration.'
    }
    $icon = Join-Path $install 'cookie-cutter.png'
    $notification = Get-ItemProperty -LiteralPath $notificationKey
    if ($notification.DisplayName -ne 'Cookie Cutter' -or $notification.IconUri -ne $icon -or
        $notification.ShowInSettings -ne 1) { throw 'Incorrect notification registration.' }
    $notices = Join-Path $install 'THIRD-PARTY-NOTICES.txt'
    foreach ($file in @($uninstall, (Join-Path $install 'LICENSE'), $icon, $notices)) {
        if ((Get-Item -LiteralPath $file).Length -eq 0) { throw "Empty file $file" }
    }
    foreach ($notice in @(
        'Lucide icons', 'Inter Regular and Bold', 'The Inter Project Authors',
        'Ubuntu Light', 'Hack Regular', 'egui-winit ', 'winit ', 'softbuffer ', 'wgpu ', 'egui-wgpu '
    )) {
        if (!(Select-String -LiteralPath $notices -SimpleMatch $notice -Quiet)) {
            throw "Missing dependency notice for $notice"
        }
    }
    $shell = New-Object -ComObject WScript.Shell
    if (Test-Path -LiteralPath $menu) { throw "Unexpected extra Start menu folder: $menu" }
    foreach ($path in @($desktop, $settingsLink)) {
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing shortcut $path" }
        $link = $shell.CreateShortcut($path)
        if ($link.TargetPath -ne $settings -or $link.Arguments -ne '') {
            throw "Wrong settings shortcut: $path"
        }
    }
    if ((Get-TestDaemon) -or (Get-CookieStatus).running) { throw 'Expected a stopped daemon.' }
    if ((& $cli --version) -cne "Cookie Cutter $Version") { throw 'CLI version mismatch.' }
    Invoke-Binary $settings '--version'
}

function Start-TestDaemon {
    $resident = Start-Process -FilePath $daemon -ArgumentList '--background' -PassThru
    Wait-Until {
        if ($resident.HasExited) { throw "Daemon startup failed with $($resident.ExitCode)." }
        (Get-CookieStatus).running
    } 'Daemon did not start.'
    $status = Get-CookieStatus
    if ($status.state -ne 'idle' -or $status.pid -ne $resident.Id -or $status.backend -ne 'win32' -or
        @(Get-TestDaemon).Count -ne 1) { throw 'Incorrect daemon status.' }
    Invoke-Binary $cli 'reload'
    Invoke-Binary $cli 'cancel'
}

function Stop-TestDaemon {
    if (Get-TestDaemon) {
        Invoke-Binary $daemon '--quit'
        Wait-Until { !(Get-TestDaemon) } 'The installed daemon did not exit.'
    }
}

Test-BinaryVersion $Installer
if ($null -ne (Get-SignInCommand)) { throw 'Use a clean account without Cookie Cutter startup settings.' }
foreach ($path in @($install, $menu, $settingsLink, $desktop, $entry, $notificationKey, $runtime, $config)) {
    if (Test-Path -LiteralPath $path) { throw "Use a clean test account. Found $path" }
}
if ($env:LOCALAPPDATA -ne $local -or $env:APPDATA -ne [Environment]::GetFolderPath('ApplicationData') -or
    (Get-Process -Name cookie-cutterd,cookie-cutter-editor,cookie-cutter-settings -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $session })) {
    throw 'Use a fresh Windows user session.'
}

try {
    Invoke-Binary $Installer '/S'
    Test-Installation
    $signIn = '"{0}" --background' -f $daemon
    if ((Get-SignInCommand) -cne $signIn) { throw 'Fresh install did not enable sign-in startup.' }
    [void][IO.Directory]::CreateDirectory($config)
    [IO.File]::WriteAllText($settingsFile, "schema_version = 1`n# " + [guid]::NewGuid().ToString('N'))
    Invoke-Binary $cli ('config check --file "' + $settingsFile + '"')
    $saved = (Get-FileHash -LiteralPath $settingsFile -Algorithm SHA256).Hash
    Start-TestDaemon
    # A busy editor must block replacement before shutdown is requested.
    $lock = [IO.File]::Open($editor, 'Open', 'Read', 'Read')
    try { Invoke-Binary $Installer '/S' 2 } finally { $lock.Dispose() }
    if (!(Get-TestDaemon)) { throw 'Busy-file check interrupted a running session.' }
    Write-Host 'Install, shortcuts, CLI, startup, reload and busy-file checks passed.'

    Set-ItemProperty -LiteralPath $entry -Name DisplayVersion -Value '0.0.0'
    Invoke-Binary $Installer '/S'
    Test-Installation
    if ((Get-SignInCommand) -cne $signIn) { throw 'Upgrade lost the sign-in preference.' }
    if ((Get-FileHash -LiteralPath $settingsFile -Algorithm SHA256).Hash -ne $saved) {
        throw 'Upgrade changed user preferences.'
    }
    Start-TestDaemon
    Stop-TestDaemon
    if ((Get-CookieStatus).state -ne 'stopped') { throw 'Unexpected status after quit.' }
    # An upgrade must restore a missing startup entry.
    Remove-ItemProperty -LiteralPath $runKey -Name 'Ovenling.CookieCutter'
    Invoke-Binary $Installer '/S'
    Test-Installation
    if ((Get-SignInCommand) -cne $signIn) { throw 'Upgrade did not restore sign-in startup.' }
    Start-TestDaemon
    Write-Host 'Upgrade, startup recovery and shutdown checks passed.'

    Invoke-Binary $uninstall '/S'
    Wait-Until {
        !(Test-Path -LiteralPath $install) -and !(Test-Path -LiteralPath $entry)
    } 'Uninstaller did not finish.'
    if ($null -ne (Get-SignInCommand)) { throw 'Uninstall left a sign-in command.' }
    if (Get-TestDaemon) { throw 'Uninstall left a daemon running.' }
    foreach ($path in @($menu, $settingsLink, $desktop, $notificationKey)) {
        if (Test-Path -LiteralPath $path) { throw "Uninstaller left $path" }
    }
    if ((Get-FileHash -LiteralPath $settingsFile -Algorithm SHA256).Hash -ne $saved) {
        throw 'Uninstall changed user preferences.'
    }
    Write-Host "Cookie Cutter $Version uninstalled. Preferences preserved."
} finally {
    Stop-TestDaemon
    if (Test-Path -LiteralPath $uninstall) { Invoke-Binary $uninstall '/S' }
}

# Only remove the disposable profile's test data after checking preservation.
foreach ($path in @($runtime, $config)) {
    if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path -Recurse -Force }
}
