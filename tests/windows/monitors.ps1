#Requires -Version 5.1
# Run on a disposable, unlocked desktop with two extended displays.
# Covers both monitors, moves the pointer and launches only the editor.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Bin)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$editor = (Resolve-Path -LiteralPath (Join-Path $Bin 'cookie-cutter-editor.exe')).ProviderPath
Add-Type -AssemblyName System.Windows.Forms
if (-not ('CaptureScreens' -as [type])) {
    Add-Type -ReferencedAssemblies System.Drawing -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class CaptureScreens {
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr mode);
    [DllImport("user32.dll")] public static extern IntPtr MonitorFromPoint(System.Drawing.Point point, int flags);
    [DllImport("shcore.dll")] public static extern int GetDpiForMonitor(IntPtr monitor, int type, out uint x, out uint y);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, [Out] int[] bounds);
}
'@
}
$previous = [CaptureScreens]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
if ($previous -eq [IntPtr]::Zero) { throw 'Cannot enable physical desktop coordinates.' }
$root = Join-Path $env:TEMP ('cookie-cutter-screens-' + [guid]::NewGuid().ToString('N'))
$forms = @()
$process = $null
$old = [Windows.Forms.Cursor]::Position
try {
    $screens = [Windows.Forms.Screen]::AllScreens
    if ($screens.Count -ne 2) { throw 'Use two extended monitors.' }
    $dpi = foreach ($screen in $screens) {
        [uint32]$x = 0
        [uint32]$y = 0
        $monitor = [CaptureScreens]::MonitorFromPoint($screen.Bounds.Location, 2)
        if ([CaptureScreens]::GetDpiForMonitor($monitor, 0, [ref]$x, [ref]$y)) {
            throw 'Cannot determine monitor scale.'
        }
        Write-Host "$($screen.DeviceName) $($screen.Bounds) DPI $x"
        $x
    }
    if ($dpi[0] -eq $dpi[1]) { throw 'Set different display scales.' }
    $full = [Windows.Forms.SystemInformation]::VirtualScreen
    [void][IO.Directory]::CreateDirectory($root)
    Copy-Item -LiteralPath $editor -Destination $root
    Copy-Item -LiteralPath (Join-Path $Bin 'cookie_cutter_windows.dll') -Destination $root
    foreach ($screen in $screens) {
        $form = New-Object Windows.Forms.Form
        $forms += $form
        $form.StartPosition = 'Manual'
        $form.FormBorderStyle = 'None'
        $form.AutoScaleMode = 'None'
        $form.Bounds = $screen.Bounds
        $form.BackColor = if ($screen.Primary) { 'Red' } else { 'Lime' }
        $form.ShowInTaskbar = $false
        $form.TopMost = $true
        $form.Show()
        $form.Bounds = $screen.Bounds
        $form.Refresh()
        if (!$screen.Primary) {
            $r = $screen.Bounds
            [Windows.Forms.Cursor]::Position = [Drawing.Point]::new($r.Left + $r.Width / 2, $r.Top + $r.Height / 2)
        }
    }
    1..12 | ForEach-Object { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 60 }
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = Join-Path $root 'cookie-cutter-editor.exe'
    $start.WorkingDirectory = $root
    $start.UseShellExecute = $false
    $start.EnvironmentVariables['APPDATA'] = "$root\roaming"
    $start.EnvironmentVariables['LOCALAPPDATA'] = "$root\local"
    $start.RedirectStandardError = $true
    $process = [Diagnostics.Process]::Start($start)
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    do {
        [Windows.Forms.Application]::DoEvents()
        Start-Sleep -Milliseconds 80
        $process.Refresh()
        if ($process.HasExited) { throw $process.StandardError.ReadToEnd() }
        if ([DateTime]::UtcNow -gt $deadline) { throw 'Editor did not open.' }
    } until ($process.MainWindowHandle -ne [IntPtr]::Zero)
    Start-Sleep -Milliseconds 1000
    $bounds = [int[]]::new(4)
    if (![CaptureScreens]::GetWindowRect($process.MainWindowHandle, $bounds)) { throw 'No editor window.' }
    if (($bounds -join ',') -ne (@($full.Left, $full.Top, $full.Right, $full.Bottom) -join ',')) {
        throw "Editor bounds $bounds do not cover $full"
    }
    # Exposed areas now turn blue. A genuine capture still shows red and green.
    foreach ($form in $forms) { $form.BackColor = 'Blue'; $form.Refresh() }
    Start-Sleep -Milliseconds 350
    $pixel = [Drawing.Bitmap]::new(1, 1)
    $graphics = [Drawing.Graphics]::FromImage($pixel)
    try {
        foreach ($screen in $screens) {
            $r = $screen.Bounds
            foreach ($x in @(($r.Left + 25), ($r.Left + [int]($r.Width * 0.86)), ($r.Right - 25))) {
                foreach ($y in @(($r.Top + 65), ($r.Top + [int]($r.Height * 0.81)), ($r.Bottom - 60))) {
                    $graphics.CopyFromScreen($x, $y, 0, 0, $pixel.Size)
                    $c = $pixel.GetPixel(0, 0)
                    if ($c.B -gt 20 -or ($screen.Primary -and ($c.R -lt 30 -or $c.G -gt 20)) -or
                        (!$screen.Primary -and ($c.G -lt 30 -or $c.R -gt 20))) {
                        throw "Unexpected capture pixel at $x,$y on $($screen.DeviceName): $c"
                    }
                }
            }
        }
        Write-Host 'Mixed-DPI capture bounds and pixels verified on both monitors.'
    } finally {
        $graphics.Dispose()
        $pixel.Dispose()
    }
} finally {
    if ($process -and !$process.HasExited) {
        [void]$process.CloseMainWindow()
        if (!$process.WaitForExit(2500)) { $process.Kill(); $process.WaitForExit() }
    }
    foreach ($form in $forms) { $form.Close(); $form.Dispose() }
    [Windows.Forms.Cursor]::Position = $old
    [void][CaptureScreens]::SetThreadDpiAwarenessContext($previous)
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
