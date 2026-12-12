# mouse-bridge.ps1 - translate real mouse clicks in the QEMU window into
# guest-side touch taps (adb input tap).
#
# WHY: FGO's battle UI ignores mouse-source input. The shipped SDL shape
# delivers clicks as BTN_MOUSE (PS/2 relative mouse), Android classifies
# them as a mouse, and the game's UI does not respond (live-proven
# 2026-12-12: a delivered click on a dialog button did nothing while an
# adb touch tap at the same coordinates worked). The usb-tablet path
# (native touchscreen mapping) was tested and rejected: qemu-xhci +
# usb-tablet booted slowly (~11 min vs ~5) and QEMU crashed in the drive
# phase. This bridge closes the gap host-side: a WH_MOUSE_LL hook captures
# the true cursor position at click time (before SDL's grab-warp
# processing, which makes GetCursorPos unreliable once the pointer is
# grabbed), maps it into the QEMU window's client area, and injects the
# tap via adb (touch source).
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/mouse-bridge.ps1
#   ... -TitlePattern qemu -AdbSerial 127.0.0.1:5555
#
# Notes:
#   - Grab handling: while SDL holds the pointer grab (relative mode) it
#     re-centers the cursor on every move, so hook-visible click positions
#     degrade to the window center. The bridge therefore releases the grab
#     with Ctrl+Alt+G whenever the window is grabbed AND already foreground
#     (on click detection, after each click batch, and periodically ~200 ms).
#     It NEVER calls SetForegroundWindow: stealing focus back after a game
#     click hijacked the user's typing in other apps (live-reported
#     2026-12-12). Grab state is read from the window title
#     ("QEMU - Press Ctrl-Alt-G to exit grab"). The tap itself goes through
#     adb (touch source), so the SDL BTN_MOUSE path is irrelevant either way.
#   - Clicks only (no drag/wheel) in v1; the tap fires on button-down.
#   - The adb call (~50-150 ms) runs between message-pump drains; clicks
#     arriving during that window can be dropped (LL hook timeout).
#     Single taps are exact.

param(
    [string]$TitlePattern = "qemu",
    [string]$Adb = "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\Google.PlatformTools_Microsoft.Winget.Source_8wekyb3d8bbwe\platform-tools\adb.exe",
    [string]$AdbSerial = "127.0.0.1:5555",
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Collections.Concurrent;
using System.Text;

public static class WinBridge {
    [StructLayout(LayoutKind.Sequential)]
    public struct POINT { public int X; public int Y; }
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }
    [StructLayout(LayoutKind.Sequential)]
    public struct MSG { public IntPtr hwnd; public uint message; public IntPtr wParam; public IntPtr lParam; public uint time; public POINT pt; }
    [StructLayout(LayoutKind.Sequential)]
    public struct MSLLHOOKSTRUCT { public POINT pt; public uint mouseData; public uint flags; public uint time; public UIntPtr dwExtraInfo; }

    public delegate IntPtr HookProc(int nCode, IntPtr wParam, IntPtr lParam);

    [DllImport("user32.dll")] public static extern IntPtr SetWindowsHookExW(int idHook, HookProc lpfn, IntPtr hMod, uint dwThreadId);
    [DllImport("user32.dll")] public static extern IntPtr CallNextHookEx(IntPtr hhk, int nCode, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool UnhookWindowsHookEx(IntPtr hhk);
    [DllImport("user32.dll")] public static extern bool PeekMessageW(out MSG msg, IntPtr hWnd, uint min, uint max, uint flags);
    [DllImport("user32.dll")] public static extern bool TranslateMessage(ref MSG msg);
    [DllImport("user32.dll")] public static extern IntPtr DispatchMessageW(ref MSG msg);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern bool ScreenToClient(IntPtr h, ref POINT p);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int EnumWindows(EnumWindowsProc proc, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder sb, int max);
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    public const int WH_MOUSE_LL = 14;
    public const int WM_LBUTTONDOWN = 0x0201;
    public const uint PM_REMOVE = 0x0001;

    public static readonly ConcurrentQueue<int[]> Clicks = new ConcurrentQueue<int[]>();
    private static HookProc _proc;
    private static IntPtr _hook = IntPtr.Zero;

    private static IntPtr HookCallback(int nCode, IntPtr wParam, IntPtr lParam) {
        if (nCode >= 0 && ((int)wParam == WM_LBUTTONDOWN)) {
            MSLLHOOKSTRUCT d = Marshal.PtrToStructure<MSLLHOOKSTRUCT>(lParam);
            Clicks.Enqueue(new int[] { d.pt.X, d.pt.Y });
        }
        return CallNextHookEx(_hook, nCode, wParam, lParam);
    }

    public static IntPtr Install() {
        _proc = new HookProc(HookCallback);
        _hook = SetWindowsHookExW(WH_MOUSE_LL, _proc, IntPtr.Zero, 0);
        return _hook;
    }
    public static void Uninstall() {
        if (_hook != IntPtr.Zero) { UnhookWindowsHookEx(_hook); _hook = IntPtr.Zero; }
    }
}
"@

function Find-QemuWindow {
    $script:foundHwnd = $null
    $cb = [WinBridge+EnumWindowsProc]{
        param($hWnd, $lParam)
        $sb = New-Object System.Text.StringBuilder 256
        [void][WinBridge]::GetWindowTextW($hWnd, $sb, 256)
        $title = $sb.ToString()
        if ($title -and [WinBridge]::IsWindowVisible($hWnd) -and
            $title.StartsWith($script:TitlePattern, [StringComparison]::OrdinalIgnoreCase)) {
            $script:foundHwnd = $hWnd
            return $false
        }
        return $true
    }
    [void][WinBridge]::EnumWindows($cb, [IntPtr]::Zero)
    if ($script:foundHwnd) { return $script:foundHwnd }
    return [IntPtr]::Zero
}

function Get-GuestSize {
    $out = & $Adb -s $AdbSerial shell wm size 2>$null | Out-String
    if ($out -match "Physical size:\s*(\d+)x(\d+)") {
        return @{ W = [int]$Matches[1]; H = [int]$Matches[2] }
    }
    return $null
}

if (-not (Test-Path $Adb)) {
    Write-Error "adb not found at $Adb (pass -Adb ...)"
}
$guest = Get-GuestSize
if (-not $guest) {
    Write-Error "could not query guest screen size via adb ($AdbSerial); is the VM up?"
}

Add-Type -AssemblyName System.Windows.Forms

function Test-Grabbed {
    if ($script:hwnd -eq [IntPtr]::Zero) { return $false }
    $sb = New-Object System.Text.StringBuilder 512
    [void][WinBridge]::GetWindowTextW($script:hwnd, $sb, 512)
    return $sb.ToString().Contains("Press Ctrl-Alt-G")
}

function Release-Grab {
    # Ctrl+Alt+G releases SDL's pointer grab so the next click carries its
    # true screen position. NEVER force-focus: only send the keys when QEMU
    # is already foreground (a game click just focused it) - forcing focus
    # would steal it back from whatever app the user switched to.
    try {
        if ($script:hwnd -ne [IntPtr]::Zero -and
            [WinBridge]::GetForegroundWindow() -eq $script:hwnd -and
            (Test-Grabbed)) {
            [System.Windows.Forms.SendKeys]::SendWait("^%g")
            return $true
        }
    } catch {
        Write-Host "warn: grab release failed: $_"
    }
    return $false
}

$hook = [WinBridge]::Install()
if ($hook -eq [IntPtr]::Zero) {
    Write-Error "SetWindowsHookExW failed"
}
$hwnd = Find-QemuWindow
$script:hwnd = $hwnd
if ($hwnd -ne [IntPtr]::Zero -and (Release-Grab)) {
    Write-Host "mouse-bridge: initial grab release sent (window was foreground+grabbed)"
}
Write-Host "mouse-bridge: guest $($guest.W)x$($guest.H), window title ~ '$TitlePattern', adb serial $AdbSerial"
if ($DryRun) { Write-Host "mouse-bridge: DRY RUN (no taps will be sent)" }
Write-Host "mouse-bridge: running - click inside the QEMU window; Ctrl+C to stop"

$taps = 0
$tapNo = 0
$loopCount = 0
$msg = New-Object WinBridge+MSG

try {
    while ($true) {
        # pump: PeekMessage drains the thread queue, which is what makes
        # WH_MOUSE_LL callbacks fire on this thread
        while ([WinBridge]::PeekMessageW([ref]$msg, [IntPtr]::Zero, 0, 0, [WinBridge]::PM_REMOVE)) {
            [void][WinBridge]::TranslateMessage([ref]$msg)
            [void][WinBridge]::DispatchMessageW([ref]$msg)
        }

        $clicks = @()
        $clicked = $null
        while ([WinBridge]::Clicks.TryDequeue([ref]$clicked)) { $clicks += ,$clicked }
        foreach ($c in $clicks) {
            if ($hwnd -eq [IntPtr]::Zero) { $hwnd = Find-QemuWindow }
            if ($hwnd -eq [IntPtr]::Zero) { continue }
            if (-not [WinBridge]::IsWindowVisible($hwnd)) { $hwnd = Find-QemuWindow; if ($hwnd -eq [IntPtr]::Zero) { continue } }

            $pt = New-Object WinBridge+POINT
            $pt.X = $c[0]; $pt.Y = $c[1]
            $winRect = New-Object WinBridge+RECT
            [void][WinBridge]::GetWindowRect($hwnd, [ref]$winRect)
            if ($pt.X -lt $winRect.Left -or $pt.X -ge $winRect.Right -or
                $pt.Y -lt $winRect.Top -or $pt.Y -ge $winRect.Bottom) { continue }

            [void][WinBridge]::ScreenToClient($hwnd, [ref]$pt)
            $cliRect = New-Object WinBridge+RECT
            [void][WinBridge]::GetClientRect($hwnd, [ref]$cliRect)
            $cw = $cliRect.Right - $cliRect.Left
            $ch = $cliRect.Bottom - $cliRect.Top
            if ($pt.X -lt 0 -or $pt.X -ge $cw -or $pt.Y -lt 0 -or $pt.Y -ge $ch -or $cw -le 0 -or $ch -le 0) { continue }

            $fx = $pt.X / $cw
            $fy = $pt.Y / $ch
            $gx = [Math]::Max(0, [Math]::Min($guest.W - 1, [int][Math]::Round($fx * $guest.W)))
            $gy = [Math]::Max(0, [Math]::Min($guest.H - 1, [int][Math]::Round($fy * $guest.H)))
            if ($DryRun) {
                Write-Host ("[dry] tap guest({0},{1}) from screen({2},{3}) client({4},{5}) frac({6:F3},{7:F3})" -f $gx, $gy, $c[0], $c[1], $pt.X, $pt.Y, $fx, $fy)
            } else {
                Release-Grab | Out-Null
                $sw = [System.Diagnostics.Stopwatch]::StartNew()
                & $Adb -s $AdbSerial shell input tap $gx $gy 2>$null | Out-Null
                $sw.Stop()
                $tapNo++
                if ($LASTEXITCODE -ne 0) {
                    Write-Host ("tap #{0} guest({1},{2}) FAILED (adb exit {3})" -f $tapNo, $gx, $gy, $LASTEXITCODE)
                } else {
                    $taps++
                    Write-Host ("tap #{0} guest({1},{2}) in {3}ms" -f $tapNo, $gx, $gy, $sw.ElapsedMilliseconds)
                }
            }
        }
        if ($clicks.Count -gt 0) { Release-Grab | Out-Null }
        # periodic grab release: keeps the grab window <= ~200 ms so even
        # rapid consecutive clicks carry true positions
        if ((++$loopCount % 40) -eq 0) { Release-Grab | Out-Null }
        Start-Sleep -Milliseconds 5
    }
}
finally {
    [WinBridge]::Uninstall()
}
