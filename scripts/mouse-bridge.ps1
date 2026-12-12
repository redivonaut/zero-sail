# mouse-bridge.ps1 - translate real mouse clicks in the QEMU window into
# guest-side touch taps (adb input tap), seamlessly (no pointer grab).
#
# WHY touch, not mouse: FGO's battle UI (Unity 2018 legacy input) reads only
# Input.touches and ignores mouse-source (BTN_MOUSE) events - live-proven
# 2026-12-12 (a delivered click on a dialog button did nothing while an adb
# touch tap at the same coordinates worked). usb-tablet (native touchscreen)
# was rejected: button-drop on QEMU 11.1.0 Windows (SDL #5301) + slow boot.
#
# HOW it stays seamless (the key design): a WH_MOUSE_LL hook SWALLOWS every
# mouse-button event whose cursor is inside the QEMU window's client rect
# (returns 1, never CallNextHookEx for it). QEMU/SDL therefore NEVER sees a
# click, so it never engages its pointer grab (relative mode) and never
# warps the cursor to the window center - the root cause of the old
# "clicks collapse to center" behavior. The bridge reads the true cursor
# position from the hook, maps client px -> guest px (wm size), and injects
# an adb touch tap. Mouse MOVE events pass through, so the host cursor moves
# normally and the user aims freely. Result: click = tap at the right spot,
# no Ctrl+Alt+G, no grab, ever.
#
# A one-time grab release is still attempted at startup (in case the window
# was grabbed before the bridge started); the swallow keeps it released
# afterwards. If the very first clicks still read center, press Ctrl+Alt+G
# once in the window to clear the pre-existing grab.
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/mouse-bridge.ps1
#   ... -TitlePattern qemu -AdbSerial 127.0.0.1:5555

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
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, IntPtr lpdwProcessId);
    [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint idAttach, uint idAttachTo, bool fAttach);
    [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int EnumWindows(EnumWindowsProc proc, IntPtr lParam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowTextW(IntPtr h, StringBuilder sb, int max);
    [DllImport("user32.dll")] public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    public const int WH_MOUSE_LL = 14;
    public const int WM_LBUTTONDOWN = 0x0201;
    public const int WM_LBUTTONUP   = 0x0202;
    public const int WM_RBUTTONDOWN = 0x0204;
    public const int WM_RBUTTONUP   = 0x0205;
    public const int WM_MBUTTONDOWN = 0x0207;
    public const int WM_MBUTTONUP   = 0x0208;
    public const uint PM_REMOVE = 0x0001;

    public static readonly ConcurrentQueue<int[]> Clicks = new ConcurrentQueue<int[]>();
    public static IntPtr QemuHwnd = IntPtr.Zero;   // set by startup/pump; read by the hook
    private static HookProc _proc;
    private static IntPtr _hook = IntPtr.Zero;

    private static bool IsInsideQemuClient(int x, int y) {
        IntPtr h = QemuHwnd;
        if (h == IntPtr.Zero) return false;
        POINT p = new POINT();
        p.X = x; p.Y = y;
        if (!ScreenToClient(h, ref p)) return false;
        RECT cli = new RECT();
        if (!GetClientRect(h, out cli)) return false;
        int cw = cli.Right - cli.Left;
        int ch = cli.Bottom - cli.Top;
        return p.X >= 0 && p.X < cw && p.Y >= 0 && p.Y < ch;
    }

    private static IntPtr HookCallback(int nCode, IntPtr wParam, IntPtr lParam) {
        if (nCode >= 0) {
            int msg = (int)wParam;
            if (msg == WM_LBUTTONDOWN || msg == WM_LBUTTONUP ||
                msg == WM_RBUTTONDOWN || msg == WM_RBUTTONUP ||
                msg == WM_MBUTTONDOWN || msg == WM_MBUTTONUP) {
                MSLLHOOKSTRUCT d = Marshal.PtrToStructure<MSLLHOOKSTRUCT>(lParam);
                if (IsInsideQemuClient(d.pt.X, d.pt.Y)) {
                    if (msg == WM_LBUTTONDOWN) {
                        Clicks.Enqueue(new int[] { d.pt.X, d.pt.Y });
                    }
                    // SWALLOW: QEMU/SDL must never see this click, or it
                    // engages its pointer grab (relative mode) and warps the
                    // cursor to the window center. Swallowed here, the bridge
                    // delivers the click as an adb touch tap and the grab
                    // never happens - no Ctrl+Alt+G, ever.
                    return (IntPtr)1;
                }
            }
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
    # Prefer an active override (`wm size WxH`) over the physical panel: when
    # one is set the guest renders - and `input tap` interprets coordinates -
    # in the override's space, not the panel's. Mapping against Physical here
    # desyncs every tap when the resolution changes at runtime (live-reported
    # 2026-12-12 during a downscale test).
    if ($out -match "Override size:\s*(\d+)x(\d+)") {
        return @{ W = [int]$Matches[1]; H = [int]$Matches[2] }
    }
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

function Test-Grabbed {
    if ($script:hwnd -eq [IntPtr]::Zero) { return $false }
    $sb = New-Object System.Text.StringBuilder 512
    [void][WinBridge]::GetWindowTextW($script:hwnd, $sb, 512)
    return $sb.ToString().Contains("Press Ctrl-Alt-G")
}

function Send-AltG {
    # One-time Ctrl+Alt+G (hardware scan codes) to clear a grab that predates
    # the bridge. After startup the hook's swallow keeps QEMU from ever
    # grabbing, so this is only a transition aid.
    [WinBridge]::keybd_event(0x11, 0x1D, 0, [UIntPtr]::Zero)   # LCTRL down
    [WinBridge]::keybd_event(0x12, 0x38, 0, [UIntPtr]::Zero)   # LALT  down
    [WinBridge]::keybd_event(0x47, 0x23, 0, [UIntPtr]::Zero)   # G     down
    [WinBridge]::keybd_event(0x47, 0x23, 2, [UIntPtr]::Zero)   # G     up
    [WinBridge]::keybd_event(0x12, 0x38, 2, [UIntPtr]::Zero)   # LALT  up
    [WinBridge]::keybd_event(0x11, 0x1D, 2, [UIntPtr]::Zero)   # LCTRL up
}

function Focus-Qemu {
    # Click-to-focus: the hook SWALLOWS in-window clicks so QEMU never grabs,
    # but that also means Windows never sees the click to activate the window
    # (live-reported 2026-12-12: user had to click the title bar to focus).
    # Re-create the expected behavior - focus QEMU when its client area is
    # clicked. Skip when already foreground, so this never yanks focus from
    # another app; it only fires on a click inside the QEMU window. A
    # A background process may not call SetForegroundWindow directly (Windows
    # foreground lock); a synthetic Alt keypress unlocks it. Empirically
    # proven 2026-12-12 - AttachThreadInput alone did NOT work here.
    if ($script:hwnd -eq [IntPtr]::Zero) { return }
    $fg = [WinBridge]::GetForegroundWindow()
    if ($fg -eq $script:hwnd) { return }
    try {
        [void][WinBridge]::keybd_event(0x12, 0x38, 0, [UIntPtr]::Zero)        # Alt down
        [void][WinBridge]::SetForegroundWindow($script:hwnd)
        [void][WinBridge]::keybd_event(0x12, 0x38, 0x0002, [UIntPtr]::Zero)   # Alt up
    } catch {
        Write-Host ("warn: focus failed: " + $_.Exception.Message)
    }
}

# Find the window and publish its hwnd to the hook BEFORE installing, so the
# very first swallowed click is evaluated against the right window.
$hwnd = Find-QemuWindow
$script:hwnd = $hwnd
[WinBridge]::QemuHwnd = $hwnd
if ($hwnd -eq [IntPtr]::Zero) {
    Write-Host "mouse-bridge: WARNING - no QEMU window at startup; the pump will keep retrying"
} else {
    $sbT = New-Object System.Text.StringBuilder 512
    [void][WinBridge]::GetWindowTextW($hwnd, $sbT, 512)
    Write-Host ("mouse-bridge: target window hwnd={0} title='{1}'" -f $hwnd.ToInt64(), $sbT.ToString())
}

$hook = [WinBridge]::Install()
if ($hook -eq [IntPtr]::Zero) {
    Write-Error "SetWindowsHookExW failed"
}
# One-time release of any grab that predates the bridge (best effort; only
# when QEMU is already foreground+grabbed - never force focus).
if ($hwnd -ne [IntPtr]::Zero -and [WinBridge]::GetForegroundWindow() -eq $hwnd -and (Test-Grabbed)) {
    Send-AltG
    Write-Host "mouse-bridge: initial grab release sent (window was foreground+grabbed)"
}
Write-Host "mouse-bridge: guest $($guest.W)x$($guest.H), window title ~ '$TitlePattern', adb serial $AdbSerial"
if ($DryRun) { Write-Host "mouse-bridge: DRY RUN (no taps will be sent)" }
Write-Host "mouse-bridge: running - click inside the QEMU window (swallowed -> adb tap); Ctrl+C to stop"

$taps = 0
$tapNo = 0
$msg = New-Object WinBridge+MSG

try {
    while ($true) {
        try {
        # pump: PeekMessage drains the thread queue, which is what makes
        # WH_MOUSE_LL callbacks fire on this thread
        while ([WinBridge]::PeekMessageW([ref]$msg, [IntPtr]::Zero, 0, 0, [WinBridge]::PM_REMOVE)) {
            [void][WinBridge]::TranslateMessage([ref]$msg)
            [void][WinBridge]::DispatchMessageW([ref]$msg)
        }

        $clicked = $null
        while ([WinBridge]::Clicks.TryDequeue([ref]$clicked)) {
            $c = $clicked
            if ($hwnd -eq [IntPtr]::Zero) { $hwnd = Find-QemuWindow; [WinBridge]::QemuHwnd = $hwnd }
            if ($hwnd -eq [IntPtr]::Zero) { continue }
            if (-not [WinBridge]::IsWindowVisible($hwnd)) {
                $hwnd = Find-QemuWindow; [WinBridge]::QemuHwnd = $hwnd
                if ($hwnd -eq [IntPtr]::Zero) { continue }
            }
            # The hook swallowed this click, so Windows never activated the
            # window; re-create click-to-focus (no-op if already focused).
            Focus-Qemu

            $pt = New-Object WinBridge+POINT
            $pt.X = $c[0]; $pt.Y = $c[1]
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
            $tapNo++
            if ($DryRun) {
                Write-Host ("[dry] tap #{0} guest({1},{2}) from screen({3},{4}) frac({5:F3},{6:F3})" -f $tapNo, $gx, $gy, $c[0], $c[1], $fx, $fy)
            } else {
                # async adb: Start-Process returns immediately so the pump (and
                # the LL hook it drives) is never stalled by the ~50-150 ms adb
                # round trip.
                Start-Process -FilePath $Adb -ArgumentList @("-s", $AdbSerial, "shell", "input", "tap", "$gx", "$gy") -NoNewWindow
                $taps++
                Write-Host ("tap #{0} guest({1},{2}) screen({3},{4})" -f $tapNo, $gx, $gy, $c[0], $c[1])
            }
        }

        # Keep the hook's window reference fresh independent of clicks: if the
        # window was not found at startup (or went away), re-find it so the
        # hook resumes swallowing. Otherwise QemuHwnd=Zero means every click
        # passes through to QEMU (grab) and is never enqueued, so the
        # click-triggered re-find inside the dequeue loop never runs - a
        # deadlock that made clicks do nothing.
        if (($hwnd -eq [IntPtr]::Zero) -or (-not [WinBridge]::IsWindowVisible($hwnd))) {
            $hwnd = Find-QemuWindow
            [WinBridge]::QemuHwnd = $hwnd
        }
        } catch {
            Write-Host ("warn: pump error: " + $_.Exception.Message)
        }
        Start-Sleep -Milliseconds 5
    }
}
finally {
    [WinBridge]::Uninstall()
}