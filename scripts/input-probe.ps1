#requires -Version 5.1
<#
.SYNOPSIS
    Host-side input probe for the QEMU SDL window (PowerShell 5.1).

.DESCRIPTION
    Finds the guest window by title, restores/focuses it, synthesizes mouse
    clicks/drags and key presses via SendInput, and captures client-area
    screenshots before/after each action with a pixel-diff percentage report.

    Coordinates are fractions (0..1) of the window CLIENT area by default,
    or client pixels when prefixed with 'px:'. Mouse positions are moved with
    SetCursorPos (raw screen coordinates; SendInput ABSOLUTE normalization maps
    to the primary monitor on multi-monitor hosts and was removed 2026-12-12).

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File scripts\input-probe.ps1 -ListWindows

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File scripts\input-probe.ps1 `
        -TitlePattern zsprobe-dummy -Actions 'click 0.5,0.5; drag 0.2,0.8 0.8,0.2 800'
#>
[CmdletBinding()]
param(
    [string]$TitlePattern = 'qemu',
    [int]$TimeoutSec = 10,
    [string]$Actions = '',
    [string]$OutDir = 'images/input-probe',
    [switch]$ListWindows,
    [switch]$NoScreenshots
)

$ErrorActionPreference = 'Stop'

function Write-Log {
    param([string]$Message, [string]$Level = 'INFO')
    $color = 'Gray'
    switch ($Level) {
        'WARN'   { $color = 'Yellow' }
        'ERROR'  { $color = 'Red' }
        'ACTION' { $color = 'Cyan' }
    }
    Write-Host ("[{0}] {1}" -f $Level, $Message) -ForegroundColor $color
}

function Exit-Script {
    param([int]$Code)
    if ($Code -eq 0) { Write-Host 'PROBE RESULT: success' -ForegroundColor Green }
    else { Write-Host 'PROBE RESULT: failure' -ForegroundColor Red }
    exit $Code
}

$source = @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;

namespace InputProbeWin32
{
    public struct POINT { public int X; public int Y; }

    [StructLayout(LayoutKind.Sequential)]
    public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }

    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT
    {
        public int dx;
        public int dy;
        public uint mouseData;
        public uint dwFlags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct KEYBDINPUT
    {
        public ushort wVk;
        public ushort wScan;
        public uint dwFlags;
        public uint time;
        public IntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT
    {
        public uint type;
        public Ul u;

        [StructLayout(LayoutKind.Explicit)]
        public struct Ul
        {
            [FieldOffset(0)] public MOUSEINPUT mi;
            [FieldOffset(0)] public KEYBDINPUT ki;
        }
    }

    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    public class WindowInfo
    {
        public IntPtr Handle;
        public uint Pid;
        public string Title;
    }

    public static class Native
    {
        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool SetProcessDPIAware();

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool EnumWindows(EnumWindowsProc proc, IntPtr lParam);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern int GetWindowTextW(IntPtr hWnd, StringBuilder text, int count);

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern int GetWindowTextLengthW(IntPtr hWnd);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool IsWindowVisible(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);

        [DllImport("user32.dll")]
        public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

        [DllImport("user32.dll")]
        public static extern IntPtr SetForegroundWindow(IntPtr hWnd);

        [DllImport("user32.dll")]
        public static extern IntPtr GetForegroundWindow();

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetClientRect(IntPtr hWnd, out RECT rect);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool ClientToScreen(IntPtr hWnd, ref POINT point);

        [DllImport("user32.dll")]
        public static extern int GetSystemMetrics(int nIndex);

        [DllImport("user32.dll")]
        public static extern uint SendInput(uint nInputs, INPUT[] inputs, int cbSize);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetCursorPos(out POINT point);

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool SetCursorPos(int x, int y);
    }

    public static class Helpers
    {
        public const int SW_RESTORE = 9;

        public const uint INPUT_MOUSE = 0;
        public const uint INPUT_KEYBOARD = 1;

        public const uint MOUSEEVENTF_MOVE = 0x00000001;
        public const uint MOUSEEVENTF_ABSOLUTE = 0x00008001;
        public const uint MOUSEEVENTF_LEFTDOWN = 0x00000002;
        public const uint MOUSEEVENTF_LEFTUP = 0x00000004;
        public const uint KEYEVENTF_KEYUP = 0x00000002;

        public static readonly int InputSize = Marshal.SizeOf(typeof(INPUT));

        private static List<WindowInfo> _results;

        public static List<WindowInfo> EnumWindowsInfo()
        {
            _results = new List<WindowInfo>();
            Native.EnumWindows(new EnumWindowsProc(EnumWindowCallback), IntPtr.Zero);
            return _results;
        }

        private static bool EnumWindowCallback(IntPtr hWnd, IntPtr lParam)
        {
            if (!Native.IsWindowVisible(hWnd)) return true;
            int len = Native.GetWindowTextLengthW(hWnd);
            if (len <= 0) return true;
            StringBuilder sb = new StringBuilder(len + 1);
            Native.GetWindowTextW(hWnd, sb, sb.Capacity);
            string title = sb.ToString();
            if (title.Length == 0) return true;
            uint pid;
            Native.GetWindowThreadProcessId(hWnd, out pid);
            WindowInfo info = new WindowInfo();
            info.Handle = hWnd;
            info.Pid = pid;
            info.Title = title;
            _results.Add(info);
            return true;
        }

        public static int[] VirtualScreenMetrics()
        {
            return new int[] {
                Native.GetSystemMetrics(76), // SM_XVIRTUALSCREEN
                Native.GetSystemMetrics(77), // SM_YVIRTUALSCREEN
                Native.GetSystemMetrics(78), // SM_CXVIRTUALSCREEN
                Native.GetSystemMetrics(79)  // SM_CYVIRTUALSCREEN
            };
        }

        public static bool SendMouse(uint flags, int absX, int absY)
        {
            INPUT input = new INPUT();
            input.type = INPUT_MOUSE;
            input.u.mi.dx = absX;
            input.u.mi.dy = absY;
            input.u.mi.dwFlags = flags;
            return Native.SendInput(1, new INPUT[] { input }, InputSize) == 1;
        }

        public static bool SendKey(ushort vk, bool keyUp)
        {
            INPUT input = new INPUT();
            input.type = INPUT_KEYBOARD;
            input.u.ki.wVk = vk;
            input.u.ki.dwFlags = keyUp ? KEYEVENTF_KEYUP : 0u;
            return Native.SendInput(1, new INPUT[] { input }, InputSize) == 1;
        }
    }
}
'@

Add-Type -TypeDefinition $source -Language CSharp -ErrorAction Stop
# Must happen before any other Win32 call so metrics/screenshot coordinates
# are physical pixels.
$null = [InputProbeWin32.Native]::SetProcessDPIAware()

function Get-ClientMapping {
    param([IntPtr]$Handle)
    $rect = New-Object InputProbeWin32.RECT
    if (-not [InputProbeWin32.Native]::GetClientRect($Handle, [ref]$rect)) {
        throw "GetClientRect failed (err=$([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    }
    $origin = New-Object InputProbeWin32.POINT
    $origin.X = 0
    $origin.Y = 0
    if (-not [InputProbeWin32.Native]::ClientToScreen($Handle, [ref]$origin)) {
        throw "ClientToScreen failed (err=$([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    }
    return [pscustomobject]@{
        OriginX  = $origin.X
        OriginY  = $origin.Y
        Width    = ($rect.Right - $rect.Left)
        Height   = ($rect.Bottom - $rect.Top)
        RectLeft = $rect.Left
        RectTop  = $rect.Top
    }
}

function Resolve-CoordToken {
    param([string]$Token, [int]$Extent, [string]$Axis, [string]$ActionName)
    # Returns a client-area pixel coordinate in [0, Extent-1].
    if ($Token.StartsWith('px:')) {
        $num = 0.0
        if (-not [double]::TryParse($Token.Substring(3), [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$num)) {
            throw "action '$ActionName': bad pixel coordinate '$Token' on $Axis axis"
        }
        $client = [int][math]::Round($num)
    }
    else {
        $frac = 0.0
        if (-not [double]::TryParse($Token, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$frac)) {
            throw "action '$ActionName': bad coordinate '$Token' on $Axis axis"
        }
        if ($frac -lt 0.0 -or $frac -gt 1.0) {
            Write-Log ("{0}: {1}-axis coordinate {2} outside 0..1 client fraction; clamping" -f $ActionName, $Axis, $Token) WARN
            if ($frac -lt 0.0) { $frac = 0.0 } else { $frac = 1.0 }
        }
        $client = [int][math]::Round($frac * $Extent)
    }
    if ($client -lt 0) { $client = 0 }
    if ($client -gt ($Extent - 1)) { $client = $Extent - 1 }
    return $client
}

function To-ScreenPoint {
    param($Map, [int]$ClientX, [int]$ClientY)
    $x = $Map.OriginX + $ClientX
    $y = $Map.OriginY + $ClientY
    if ($x -lt $Map.OriginX) { $x = $Map.OriginX }
    if ($x -gt ($Map.OriginX + $Map.Width - 1)) { $x = $Map.OriginX + $Map.Width - 1 }
    if ($y -lt $Map.OriginY) { $y = $Map.OriginY }
    if ($y -gt ($Map.OriginY + $Map.Height - 1)) { $y = $Map.OriginY + $Map.Height - 1 }
    return @($x, $y)
}

function Send-MouseRaw {
    param([int]$ScreenX, [int]$ScreenY, [uint32]$ExtraFlags = 0)
    # Move with SetCursorPos (raw screen coordinates, exact on every monitor),
    # then inject the button/move event at the current position. Do NOT use
    # SendInput ABSOLUTE normalization: on this multi-monitor host the 0-65535
    # range maps to the PRIMARY monitor, not the virtual screen (live-verified
    # 2026-12-12: a normalized target of (896,492) landed at (1264,478), the
    # primary-monitor mapping of the same normalized values), so virtual-screen
    # normalization put every click at the wrong screen position.
    if (-not [InputProbeWin32.Native]::SetCursorPos($ScreenX, $ScreenY)) {
        throw "SetCursorPos failed (err=$([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    }
    if (-not [InputProbeWin32.Helpers]::SendMouse($ExtraFlags, 0, 0)) {
        throw "SendInput(mouse) failed (err=$([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    }
}

function Send-Key {
    param([Parameter(Mandatory=$true)][string]$KeyName)
    $vk = Get-VkForKey $KeyName
    if (-not [InputProbeWin32.Helpers]::SendKey([uint16]$vk, $false)) {
        throw "SendInput(key down) failed (err=$([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    }
    Start-Sleep -Milliseconds 40
    if (-not [InputProbeWin32.Helpers]::SendKey([uint16]$vk, $true)) {
        throw "SendInput(key up) failed (err=$([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
    }
}

function Save-Screenshot {
    param([string]$Path, $Map)
    if ($Map.Width -le 0 -or $Map.Height -le 0) { throw 'client rect has zero size' }
    $bmp = New-Object System.Drawing.Bitmap ($Map.Width), ($Map.Height), ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    try {
        $gfx = [System.Drawing.Graphics]::FromImage($bmp)
        try {
            $gfx.CopyFromScreen($Map.OriginX, $Map.OriginY, 0, 0, $bmp.Size)
        }
        finally {
            $gfx.Dispose()
        }
        $bmp.Save($Path, [System.Drawing.Imaging.ImageFormat]::Png)
    }
    finally {
        $bmp.Dispose()
    }
}

function Get-DiffPercent {
    param([string]$PathA, [string]$PathB)
    if (-not (Test-Path -LiteralPath $PathA) -or -not (Test-Path -LiteralPath $PathB)) { return -1.0 }
    $bmpA = New-Object System.Drawing.Bitmap ($PathA)
    $bmpB = New-Object System.Drawing.Bitmap ($PathB)
    try {
        if ($bmpA.Width -ne $bmpB.Width -or $bmpA.Height -ne $bmpB.Height) { return -1.0 }
        $width = $bmpA.Width
        $height = $bmpA.Height
        $rect = New-Object System.Drawing.Rectangle 0, 0, $width, $height
        $strideA = $width * 4
        $fmt = [System.Drawing.Imaging.PixelFormat]::Format32bppArgb
        $dataA = $bmpA.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, $fmt)
        try {
            $dataB = $bmpB.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly, $fmt)
            try {
                $bufA = New-Object byte[] $strideA
                $bufB = New-Object byte[] $strideA
                [Runtime.InteropServices.Marshal]::Copy($dataA.Scan0, $bufA, 0, $strideA)
                [Runtime.InteropServices.Marshal]::Copy($dataB.Scan0, $bufB, 0, $strideA)
            }
            finally {
                $bmpB.UnlockBits($dataB)
            }
        }
        finally {
            $bmpA.UnlockBits($dataA)
        }
        $changed = 0
        $total = $width * $height
        for ($y = 0; $y -lt $height; $y++) {
            $row = $y * $strideA
            for ($x = 0; $x -lt $width; $x++) {
                $i = $row + ($x * 4)
                # Compare R/G/B only; ignore the alpha channel.
                if ($bufA[$i] -ne $bufB[$i] -or $bufA[$i + 1] -ne $bufB[$i + 1] -or $bufA[$i + 2] -ne $bufB[$i + 2]) {
                    $changed++
                }
            }
        }
        return [math]::Round(($changed / $total) * 100.0, 3)
    }
    finally {
        $bmpA.Dispose()
        $bmpB.Dispose()
    }
}

function Get-VkForKey {
    param([Parameter(Mandatory=$true)][string]$KeyName)
    $map = @{
        'ESC'     = 0x1B; '1' = 0x31; '2' = 0x32; '3' = 0x33; '4' = 0x34; '5' = 0x35
        '6' = 0x36; '7' = 0x37; '8' = 0x38; '9' = 0x39; '0' = 0x30
        'MINUS'   = 0xBD; 'EQUALS' = 0xBB; 'LEFTBRACKET' = 0xDB; 'RIGHTBRACKET' = 0xDD
        'SEMICOLON' = 0xBA; 'QUOTE' = 0xDE; 'BACKSLASH' = 0xDC; 'COMMA' = 0xBC
        'PERIOD'  = 0xBE; 'SLASH' = 0xBF; 'BACKTICK' = 0xC0
        'BACK'    = 0x08; 'TAB' = 0x09; 'ENTER' = 0x0D; 'MENU' = 0x12
        'CAPSLOCK' = 0x14; 'LSHIFT' = 0xA0; 'RSHIFT' = 0xA1; 'LCTRL' = 0xA2
        'RCTRL'   = 0xA3; 'LWIN' = 0x5B; 'RWIN' = 0x5C; 'SPACE' = 0x20
        'PRIOR'   = 0x21; 'PAGEUP' = 0x21; 'NEXT' = 0x22; 'PAGEDOWN' = 0x22
        'END'     = 0x23; 'HOME' = 0x24; 'LEFT' = 0x25; 'UP' = 0x26
        'RIGHT'   = 0x27; 'DOWN' = 0x28; 'SELECT' = 0x29; 'PRINT' = 0x2A
        'EXECUTE' = 0x2B; 'PRINTSCREEN' = 0x2C; 'INSERT' = 0x2D; 'DELETE' = 0x2E
        'HELP'    = 0x2F; 'APPS' = 0x5D
        'NUMPAD0' = 0x60; 'NUMPAD1' = 0x61; 'NUMPAD2' = 0x62; 'NUMPAD3' = 0x63
        'NUMPAD4' = 0x64; 'NUMPAD5' = 0x65; 'NUMPAD6' = 0x66; 'NUMPAD7' = 0x67
        'NUMPAD8' = 0x68; 'NUMPAD9' = 0x69; 'MULTIPLY' = 0x6A; 'ADD' = 0x6B
        'SUBTRACT' = 0x6D; 'DECIMAL' = 0x6E; 'DIVIDE' = 0x6F
        'F1' = 0x70; 'F2' = 0x71; 'F3' = 0x72; 'F4' = 0x73; 'F5' = 0x74
        'F6' = 0x75; 'F7' = 0x76; 'F8' = 0x77; 'F9' = 0x78; 'F10' = 0x79
        'F11' = 0x7A; 'F12' = 0x7B; 'NUMLOCK' = 0x90; 'SCROLL' = 0x91
        'SHIFT'   = 0x10; 'CTRL' = 0xA2; 'ALT' = 0x12
    }
    $key = $KeyName.ToUpperInvariant()
    if ($map.ContainsKey($key)) { return [uint16]$map[$key] }
    if ($key.Length -eq 1) {
        $ch = $key[0]
        # VK codes for A-Z and 0-9 match their ASCII codes.
        if (($ch -ge 'A' -and $ch -le 'Z') -or ($ch -ge '0' -and $ch -le '9')) {
            return [uint16][char]$ch
        }
    }
    throw "unknown key name '$KeyName' (supported: ESC, ENTER, BACK, HOME, END, TAB, SPACE, MENU, arrows, F1-F12, A-Z, 0-9, NUMPAD0-9, punctuation names)"
}

function Invoke-ClickAction {
    param([string[]]$Tokens, $Map)
    if ($Tokens.Count -ne 2) { throw "click expects 1 coordinate token, got $($Tokens.Count - 1)" }
    $xy = $Tokens[1].Split(',')
    if ($xy.Count -ne 2) { throw "click coordinate must be 'X,Y', got '$($Tokens[1])'" }
    $cx = Resolve-CoordToken $xy[0] $Map.Width 'x' 'click'
    $cy = Resolve-CoordToken $xy[1] $Map.Height 'y' 'click'
    $scr = To-ScreenPoint $Map $cx $cy
    Send-MouseRaw $scr[0] $scr[1]
    Send-MouseRaw $scr[0] $scr[1] ([InputProbeWin32.Helpers]::MOUSEEVENTF_LEFTDOWN)
    Start-Sleep -Milliseconds 30
    Send-MouseRaw $scr[0] $scr[1] ([InputProbeWin32.Helpers]::MOUSEEVENTF_LEFTUP)
    return "client($cx,$cy) screen($($scr[0]),$($scr[1]))"
}

function Invoke-DragAction {
    param([string[]]$Tokens, $Map)
    if ($Tokens.Count -ne 4) { throw "drag expects 'X1,Y1 X2,Y2 DUR_MS', got $($Tokens.Count - 1) tokens" }
    $p1 = $Tokens[1].Split(',')
    $p2 = $Tokens[2].Split(',')
    if ($p1.Count -ne 2 -or $p2.Count -ne 2) { throw "drag coordinates must be 'X,Y' pairs, got '$($Tokens[1])' and '$($Tokens[2])'" }
    $dur = 0
    if (-not [int]::TryParse($Tokens[3], [ref]$dur) -or $dur -le 0) { throw "drag duration must be a positive integer in ms, got '$($Tokens[3])'" }
    $cx1 = Resolve-CoordToken $p1[0] $Map.Width 'x' 'drag'
    $cy1 = Resolve-CoordToken $p1[1] $Map.Height 'y' 'drag'
    $cx2 = Resolve-CoordToken $p2[0] $Map.Width 'x' 'drag'
    $cy2 = Resolve-CoordToken $p2[1] $Map.Height 'y' 'drag'
    $s1 = To-ScreenPoint $Map $cx1 $cy1
    $s2 = To-ScreenPoint $Map $cx2 $cy2
    Send-MouseRaw $s1[0] $s1[1]
    Start-Sleep -Milliseconds 30
    Send-MouseRaw $s1[0] $s1[1] ([InputProbeWin32.Helpers]::MOUSEEVENTF_LEFTDOWN)
    $steps = [int][math]::Ceiling($dur / 16.0)
    if ($steps -lt 2) { $steps = 2 }
    $perStep = [int][math]::Round($dur / $steps)
    if ($perStep -lt 1) { $perStep = 1 }
    for ($i = 1; $i -le $steps; $i++) {
        $t = $i / $steps
        $ix = [int][math]::Round($s1[0] + (($s2[0] - $s1[0]) * $t))
        $iy = [int][math]::Round($s1[1] + (($s2[1] - $s1[1]) * $t))
        Send-MouseRaw $ix $iy
        Start-Sleep -Milliseconds $perStep
    }
    Send-MouseRaw $s2[0] $s2[1] ([InputProbeWin32.Helpers]::MOUSEEVENTF_LEFTUP)
    return "client(($cx1,$cy1)->($cx2,$cy2)) screen(($($s1[0]),$($s1[1]))->($($s2[0]),$($s2[1]))) ${dur}ms/$steps steps"
}

# ---------------------------------------------------------------- main flow
try {
    Add-Type -AssemblyName System.Drawing

    if ($ListWindows) {
        Write-Host 'Top-level visible windows (pid, hwnd, title):'
        $infos = [InputProbeWin32.Helpers]::EnumWindowsInfo()
        if ($infos.Count -eq 0) {
            Write-Host '  (none)'
        }
        foreach ($w in $infos) {
            Write-Host ("  {0,6}  0x{1:X}  {2}" -f $w.Pid, $w.Handle.ToInt64(), $w.Title)
        }
        Exit-Script 0
    }

    Write-Log ("searching for window matching '{0}' (timeout {1}s)..." -f $TitlePattern, $TimeoutSec)
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    $window = $null
    $matchCount = 0
    while ($true) {
        $matches2 = @([InputProbeWin32.Helpers]::EnumWindowsInfo() | Where-Object {
            $_.Title.StartsWith($TitlePattern, [StringComparison]::OrdinalIgnoreCase)
        })
        $matchCount = $matches2.Count
        if ($matchCount -gt 0) { $window = $matches2[0]; break }
        if ((Get-Date) -ge $deadline) { break }
        Start-Sleep -Milliseconds 500
    }
    if (-not $window) {
        Write-Log ("window matching '{0}' not found within {1}s" -f $TitlePattern, $TimeoutSec) ERROR
        Exit-Script 2
    }
    if ($matchCount -gt 1) {
        Write-Log ("{0} windows match '{1}'; using first: '{2}'" -f $matchCount, $TitlePattern, $window.Title) WARN
    }
    Write-Log ("found window '{0}' (pid={1}, hwnd=0x{2:X})" -f $window.Title, $window.Pid, $window.Handle.ToInt64())

    $null = [InputProbeWin32.Native]::ShowWindow($window.Handle, [InputProbeWin32.Helpers]::SW_RESTORE)
    Start-Sleep -Milliseconds 300
    $null = [InputProbeWin32.Native]::SetForegroundWindow($window.Handle)
    Start-Sleep -Milliseconds 300
    $fg = [InputProbeWin32.Native]::GetForegroundWindow()
    if ($fg.ToInt64() -ne $window.Handle.ToInt64()) {
        Write-Log ("WARNING: '{0}' is NOT the foreground window (foreground=0x{1:X}); input may land elsewhere" -f $window.Title, $fg.ToInt64()) WARN
    }
    else {
        Write-Log 'window restored and focused'
    }

    $map = Get-ClientMapping $window.Handle
    if ($map.Width -le 0 -or $map.Height -le 0) {
        Write-Log 'client rect has zero size; window may be minimized or hidden' ERROR
        Exit-Script 3
    }
    Write-Log ("client area {0}x{1} at screen ({2},{3})" -f $map.Width, $map.Height, $map.OriginX, $map.OriginY)

    $actionList = @($Actions -split ';' | ForEach-Object { $_.Trim() } | Where-Object { $_.Length -gt 0 })
    if ($actionList.Count -eq 0) {
        Write-Log 'no actions specified; nothing to send'
        Exit-Script 0
    }

    if (-not $NoScreenshots) {
        if (-not [IO.Path]::IsPathRooted($OutDir)) { $OutDir = Join-Path (Get-Location).Path $OutDir }
        if (-not (Test-Path -LiteralPath $OutDir)) { $null = New-Item -ItemType Directory -Path $OutDir -Force }
        Write-Log ("screenshots -> {0}" -f $OutDir)
    }

    $sent = 0
    $failed = 0
    $shotCount = 0
    $index = 0
    foreach ($action in $actionList) {
        $index++
        $tokens = @($action -split '\s+' | Where-Object { $_.Length -gt 0 })
        $verb = $tokens[0].ToLowerInvariant()
        Write-Log ("[{0}/{1}] action: {2}" -f $index, $actionList.Count, $action) ACTION
        $beforePath = $null
        $afterPath = $null
        if (-not $NoScreenshots) {
            $beforePath = Join-Path $OutDir ("{0:D2}_{1}_before.png" -f $index, $verb)
            $afterPath = Join-Path $OutDir ("{0:D2}_{1}_after.png" -f $index, $verb)
            Save-Screenshot $beforePath $map
            $shotCount += 1
        }
        try {
            $detail = ''
            switch ($verb) {
                'click' { $detail = Invoke-ClickAction $tokens $map }
                'drag'  { $detail = Invoke-DragAction $tokens $map }
                'key'   {
                    if ($tokens.Count -ne 2) { throw "key expects 1 key-name token, got $($tokens.Count - 1)" }
                    Send-Key $tokens[1]
                    $detail = "key '$($tokens[1])' (VK=0x{0:X2})" -f (Get-VkForKey $tokens[1])
                }
                default { throw "unknown action '$($tokens[0])' (expected click/drag/key)" }
            }
            $sent++
            $diffText = 'n/a'
            if (-not $NoScreenshots) {
                Start-Sleep -Milliseconds 300
                Save-Screenshot $afterPath $map
                $shotCount += 1
                $pct = Get-DiffPercent $beforePath $afterPath
                if ($pct -lt 0) { $diffText = 'n/a (size mismatch)' }
                else { $diffText = ('{0:F3}%' -f $pct) }
            }
            Write-Log ("[{0}/{1}] sent {2} {3}; changed pixels: {4}" -f $index, $actionList.Count, $verb, $detail, $diffText) ACTION
        }
        catch {
            $failed++
            Write-Log ("[{0}/{1}] FAILED {2}: {3}" -f $index, $actionList.Count, $verb, $_.Exception.Message) ERROR
        }
        Start-Sleep -Milliseconds 250
    }

    Write-Host ''
    Write-Host '--- summary ---'
    Write-Host ("window      : {0} (pid={1})" -f $window.Title, $window.Pid)
    Write-Host ("actions     : {0} requested, {1} sent, {2} failed" -f $actionList.Count, $sent, $failed)
    if (-not $NoScreenshots) {
        Write-Host ("screenshots : {0} files in {1}" -f $shotCount, $OutDir)
    }
    if ($failed -gt 0 -or $sent -eq 0) { Exit-Script 1 }
    Exit-Script 0
}
catch {
    Write-Log $_.Exception.Message ERROR
    Exit-Script 1
}
