#Requires -Version 5.1
# Interactive smoke test. Use an unlocked test desktop; sends pointer and key
# input only to the launched editor. Never reads the clipboard or captures a document.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Bin,
      [ValidateSet('auto','cpu','dx12')][string]$Renderer = 'auto')
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms
if (!('CookieCutterGui' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class CookieCutterGui {
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr window, int x, int y, int w, int h, bool redraw);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint x, uint y, uint data, UIntPtr info);
}
'@
}
function Assert-Active($proc) {
    $proc.Refresh()
    if ($proc.HasExited -or $proc.MainWindowHandle -ne [CookieCutterGui]::GetForegroundWindow()) {
        throw 'Test window lost focus.'
    }
}
function Read-Probe {
    $sample = [Drawing.Bitmap]::new(100,24)
    $graphics = [Drawing.Graphics]::FromImage($sample)
    try {
        $graphics.CopyFromScreen(($cx - 50), ($cy - 12), 0, 0, $sample.Size)
        $pixels = [int[]]::new(2400)
        for ($y = 0; $y -lt 24; $y++) {
            for ($x = 0; $x -lt 100; $x++) {
                $pixels[100*$y+$x] = $sample.GetPixel($x,$y).ToArgb()
            }
        }
        return ,$pixels
    } finally { $graphics.Dispose(); $sample.Dispose() }
}
function Count-Changes {
    $pixels = Read-Probe
    $changed = 0
    for ($i = 0; $i -lt $pixels.Length; $i++) {
        if ($pixels[$i] -ne $baseline[$i]) { $changed++ }
    }
    return $changed
}
# Wait for an actual frame. WARP in a virtual machine can queue several
# input events while it is presenting a large window.
function Wait-Probe($proc, $tool, [bool]$undo) {
    $limit = [DateTime]::UtcNow.AddSeconds(8)
    do {
        Start-Sleep -Milliseconds 80
        Assert-Active $proc
        $ink = Count-Changes
        if ($undo -and $ink -eq 0) { return }
        if (!$undo -and $ink -ge 70) { return $ink }
    } while ([DateTime]::UtcNow -lt $limit)
    if ($undo) { throw "Undo left stale $tool pixels" }
    throw "Missing ${tool}: $ink pixels"
}
$root = Join-Path $env:TEMP ('cookie-cutter-render-' + [guid]::NewGuid().ToString('N'))
$oldDpi = [CookieCutterGui]::SetThreadDpiAwarenessContext([IntPtr]::new(-4))
$oldPointer = [Windows.Forms.Cursor]::Position
$running = @()
try {
    $bounds = [Windows.Forms.SystemInformation]::VirtualScreen
    $cx = [int]($bounds.Left + $bounds.Width / 2)
    $cy = [int]($bounds.Top + $bounds.Height / 2)
    $null = New-Item -ItemType Directory $root
    $dll = 'cookie_cutter_windows.dll'
    Copy-Item -LiteralPath (Join-Path $Bin $dll) -Destination $root
    foreach ($part in @('settings','editor')) {
        $exe = "cookie-cutter-$part.exe"
        Copy-Item -LiteralPath (Join-Path $Bin $exe) -Destination $root
        $info = [Diagnostics.ProcessStartInfo]::new()
        $info.UseShellExecute = $false
        $info.WorkingDirectory = $root
        $info.FileName = Join-Path $root $exe
        $info.EnvironmentVariables['COOKIE_CUTTER_RENDERER'] = $Renderer
        $info.EnvironmentVariables['APPDATA'] = "$root\roaming"
        $info.EnvironmentVariables['LOCALAPPDATA'] = "$root\local"
        $info.RedirectStandardError = $true
        if ($part -eq 'editor') {
            $info.Arguments = '--stdin'
            $info.RedirectStandardInput = $true
        }
        $proc = [Diagnostics.Process]::Start($info)
        $running += $proc
        $stderr = $proc.StandardError.ReadToEndAsync()
        if ($part -eq 'editor') {
            $image = [Drawing.Bitmap]::new(840, 540)
            $g = [Drawing.Graphics]::FromImage($image)
            $g.Clear([Drawing.Color]::CadetBlue)
            # High-frequency detail makes blur observable even on a flat image.
            for ($x = 340; $x -lt 500; $x += 8) {
                $g.FillRectangle([Drawing.Brushes]::MidnightBlue, $x, 190, 4, 160)
            }
            $g.Dispose()
            $image.Save($proc.StandardInput.BaseStream, [Drawing.Imaging.ImageFormat]::Png)
            $proc.StandardInput.Close()
            $image.Dispose()
        }
        $limit = [DateTime]::UtcNow.AddSeconds(30)
        do {
            Start-Sleep -Milliseconds 120
            $proc.Refresh()
            if ($proc.HasExited) { throw "$part failed: $($stderr.Result)" }
            if ([DateTime]::UtcNow -gt $limit) { throw "$part startup timed out" }
        } until ($proc.MainWindowHandle -ne [IntPtr]::Zero -and $proc.MainWindowTitle -like 'Cookie Cutter*')
        if (!(($proc.Modules | ForEach-Object FileName) -contains (Join-Path $root $dll))) {
            throw "$part did not load the adjacent application DLL"
        }
        if ($part -eq 'settings') {
            if (![CookieCutterGui]::MoveWindow($proc.MainWindowHandle, 100, 80, 850, 660, $true)) { throw 'Settings resize failed' }
            Start-Sleep -Milliseconds 700
            if (!$proc.Responding) { throw 'Settings stopped responding' }
        } else {
            Start-Sleep -Milliseconds 1400
            Assert-Active $proc
            $baseline = Read-Probe
            if ($baseline -notcontains [Drawing.Color]::CadetBlue.ToArgb() -or
                $baseline -notcontains [Drawing.Color]::MidnightBlue.ToArgb()) {
                throw 'Incorrect imported background'
            }
            foreach ($tool in @(
                @{key='a'; name='arrow'; start=0; end=0},
                @{key='p'; name='pencil'; start=0; end=0},
                @{key='u'; name='rectangle'; start=0; end=96},
                @{key='o'; name='ellipse'; start=0; end=96},
                @{key='l'; name='blur'; start=-60; end=60}
            )) {
                Assert-Active $proc
                [Windows.Forms.SendKeys]::SendWait($tool.key)
                Start-Sleep -Milliseconds 300
                Assert-Active $proc
                $null = [CookieCutterGui]::SetCursorPos(($cx - 180), ($cy + $tool.start))
                Start-Sleep -Milliseconds 150
                [CookieCutterGui]::mouse_event(2,0,0,0,[UIntPtr]::Zero)
                try {
                    foreach ($step in 1..12) {
                        $y = $cy + $tool.start + ($tool.end - $tool.start)*$step/12
                        $null = [CookieCutterGui]::SetCursorPos(($cx - 180 + $step * 30), $y)
                        Start-Sleep -Milliseconds 35
                    }
                } finally { [CookieCutterGui]::mouse_event(4,0,0,0,[UIntPtr]::Zero) }
                $ink = Wait-Probe $proc $tool.name $false
                [Windows.Forms.SendKeys]::SendWait('^z')
                Wait-Probe $proc $tool.name $true
                Write-Host "$($tool.name) ($ink pixels) and undo verified."
            }
        }
        Assert-Active $proc
        if (!$proc.CloseMainWindow()) { throw "$part refused to close" }
        if (!$proc.WaitForExit(10000)) { throw "$part failed to close" }
        $diagnostic = $stderr.Result
        Write-Host "$part ($($proc.ExitCode)) $diagnostic"
        if ($proc.ExitCode -ne $(if ($part -eq 'settings') { 0 } else { 2 })) { throw "Unexpected exit code for $part" }
        if ($diagnostic -notmatch 'Cookie Cutter renderer: (CPU|DX12)') { throw 'Missing renderer diagnostic' }
        if ($Renderer -ne 'auto' -and $Matches[1] -ne $Renderer) { throw 'Requested renderer unavailable' }
        if ($Renderer -eq 'dx12' -and $diagnostic -match 'renderer: CPU') { throw 'DX12 failed during presentation' }
    }
} finally {
    foreach ($proc in $running) {
        if (!$proc.HasExited) { $proc.Kill(); $proc.WaitForExit() }
        $proc.Dispose()
    }
    [Windows.Forms.Cursor]::Position = $oldPointer
    $null = [CookieCutterGui]::SetThreadDpiAwarenessContext($oldDpi)
    Remove-Item -LiteralPath $root -Recurse -Force
}
