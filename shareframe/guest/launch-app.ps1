# Starts one app for WinApps' per-app Looking Glass mode and keeps it on its own IDD monitor.
# Run in the signed-in user's session by task "WinAppsLaunch<Slot>" (see provision.bat), which runs launch-<Slot>.cmd,
# written by lookingglass.sh.
#
#   launch-app.ps1 -Slot <n> -Exe <path> [-ArgsB64 <base64 UTF-8 arguments>] [-Crop]
#
# -Crop (the client crops to the app): the monitor keeps its size and the app keeps its own; it is only
#   moved onto the monitor, its visible frame at the top left, and kept there. The IDD helper resizes it when the
#   Linux window is resized and reports its frame, which the client shows. Without -Crop:
# - The app's window is placed to fill monitor <Slot> exactly (restored, not maximized, so its own frame and
#   buttons stay visible: the Linux window *is* that frame). It is refitted whenever the monitor changes size.
# - C:\ProgramData\WinApps\slot-<n>.state: "running <pid>", then "exited" when the app is gone.
# - If C:\ProgramData\WinApps\slot-<n>.recall appears (the Linux window was closed), the app is moved to the primary
#   monitor and tracking ends, so it is never stranded on a monitor nobody sees.
# - Afterwards it keeps the empty monitor empty (windows opening there go to the primary monitor) until the next launch.
param([int]$Slot, [string]$Exe, [string]$ArgsB64 = '', [switch]$Crop)

$dir    = 'C:\ProgramData\WinApps'
$state  = "$dir\slot-$Slot.state"
$recall = "$dir\slot-$Slot.recall"
Remove-Item $recall -ErrorAction SilentlyContinue
Start-Transcript -Path "$dir\slot-$Slot.log" -Force | Out-Null   # for debugging: what happened to the last launch

Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int w, int hh, uint f);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
  [DllImport("user32.dll")] public static extern bool IsWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint cmd);
  [DllImport("user32.dll")] static extern int GetWindowTextLength(IntPtr h);
  [DllImport("user32.dll")] static extern int GetWindowLong(IntPtr h, int i);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int a, out int v, int s);
  // Top-level windows a user sees: visible, unowned, not tool windows, not cloaked (z-order, top first).
  public static System.Collections.Generic.List<IntPtr> Shown() {
    var list = new System.Collections.Generic.List<IntPtr>();
    EnumWindows((h, l) => {
      int cloaked;
      if (IsWindowVisible(h) && GetWindow(h, 4 /* GW_OWNER */) == IntPtr.Zero &&
          (GetWindowLong(h, -20) & 0x80 /* WS_EX_TOOLWINDOW */) == 0 &&
          !(DwmGetWindowAttribute(h, 14 /* DWMWA_CLOAKED */, out cloaked, 4) == 0 && cloaked != 0))
        list.Add(h);
      return true;
    }, IntPtr.Zero);
    return list;
  }
  public static bool Titled(IntPtr h) { return GetWindowTextLength(h) > 0; }
  public static uint Pid(IntPtr h) { uint p; GetWindowThreadProcessId(h, out p); return p; }
  public static bool Resizable(IntPtr h) { return (GetWindowLong(h, -16) & 0x40000 /* WS_THICKFRAME */) != 0; }
  [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr h, int a, out RECT r, int s);
  // The visible frame, without the invisible resize borders (DWMWA_EXTENDED_FRAME_BOUNDS).
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, System.Text.StringBuilder s, int n);
  public static string Class(IntPtr h) { var s = new System.Text.StringBuilder(64); GetClassName(h, s, 64); return s.ToString(); }
  public static RECT Frame(IntPtr h) { RECT r; if (DwmGetWindowAttribute(h, 9, out r, 16) != 0) GetWindowRect(h, out r); return r; }
}
"@
$SWP_NOZORDER = 0x0004; $SWP_NOACTIVATE = 0x0010; $SW_RESTORE = 9

# Monitor rect for a slot: the IDD helper publishes HKLM\SOFTWARE\LookingGlass\IDD\MonitorLayout
# ("slot=n;device=..;x=..;y=..;w=..;h=.."). Fallback: Looking Glass screens left to right (slot 0 = primary).
function Get-SlotRect([int]$n) {
  $layout = (Get-ItemProperty 'HKLM:\SOFTWARE\LookingGlass\IDD' -Name MonitorLayout -ErrorAction SilentlyContinue).MonitorLayout
  foreach ($e in @($layout)) {
    if ($e -match "^slot=$n;.*x=(-?\d+);y=(-?\d+);w=(\d+);h=(\d+)") {
      return [Drawing.Rectangle]::new([int]$Matches[1], [int]$Matches[2], [int]$Matches[3], [int]$Matches[4])
    }
  }
  # ponytail: position-order fallback until the helper with MonitorLayout is installed
  $screens = [Windows.Forms.Screen]::AllScreens | Sort-Object { -not $_.Primary }, { $_.Bounds.X }
  if ($n -lt $screens.Count) { return $screens[$n].Bounds }
  return $null
}

$argText = if ($ArgsB64) { [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($ArgsB64)) } else { '' }

# Console programs (PE subsystem 3): Windows 11 hands their console to Windows Terminal, one shared window with tabs
# that no single app can have. The classic console host gives the program its own window, owned by the started
# process.
function Test-ConsoleExe([string]$path) {
  try {
    $b = [IO.File]::ReadAllBytes($path)
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    return [BitConverter]::ToUInt16($b, $pe + 0x5C) -eq 3
  } catch { return $false }
}
if (Test-ConsoleExe $Exe) {
  $argText = ('"{0}" {1}' -f $Exe, $argText).TrimEnd()
  $Exe = "$env:SystemRoot\System32\conhost.exe"
}

# Windows shown before the start: anything new after it may be the app's.
$before = [Collections.Generic.HashSet[IntPtr]]::new([W]::Shown())

# Writes this slot's state for the Linux side. Retried: the guest agent briefly holds the file open while the Linux
# side reads it (every second), and a lost "exited" would leave the app's Linux window open for good.
function Set-State {
  param([Parameter(ValueFromPipeline)][string]$Text)
  for ($i = 0; $i -lt 30; $i++) {
    try { [IO.File]::WriteAllText($state, $Text); return } catch { Start-Sleep -Milliseconds 100 }
  }
  "could not write $state"
}

try {
  $p = if ($argText) { Start-Process -FilePath $Exe -ArgumentList $argText -PassThru }
       else          { Start-Process -FilePath $Exe -PassThru }
} catch { "exited" | Set-State; exit 1 }
"running $($p.Id)" | Set-State

# The app's window, top of the z-order first:
# - one of the started process or its children (a console window counts as its program's, so with conhost.exe in
#   front it is the child's), splash screens without a title included;
# - otherwise a titled window that wasn't there before the start: apps that hand over to an instance already running
#   (File Explorer's folders belong to the shell's explorer.exe, Edge, single-instance apps).
function Find-AppWindow {
  $pids = @($p.Id) + @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id)" -ErrorAction SilentlyContinue |
                       ForEach-Object { $_.ProcessId })
  $shown = [W]::Shown()
  $own = $shown | Where-Object { $pids -contains [W]::Pid($_) } | Select-Object -First 1
  if ($own) { return $own }
  return $shown | Where-Object { -not $before.Contains($_) -and [W]::Titled($_) } | Select-Object -First 1
}

$hwnd = $null
for ($i = 0; $i -lt 100 -and -not $hwnd; $i++) { Start-Sleep -Milliseconds 200; $hwnd = Find-AppWindow }
if (-not $hwnd) { "no window found for $Exe (pid $($p.Id))"; "exited" | Set-State; exit 1 }

function Track([IntPtr]$h) {
  $script:trackedPid = [W]::Pid($h)
  # (a window handed over to another instance: File Explorer's shell, Edge, single-instance apps)
  $parent = (Get-CimInstance Win32_Process -Filter "ProcessId=$trackedPid" -ErrorAction SilentlyContinue).ParentProcessId
  $script:handedOver = $trackedPid -ne $p.Id -and $parent -ne $p.Id
  "running $([W]::Pid($h))" | Set-State
  "window $h of pid $([W]::Pid($h)) (resizable $([W]::Resizable($h))), slot rect $(Get-SlotRect $Slot)"
}
Track $hwnd

$last = $null; $lostAt = $null
while ($true) {
  if (-not [W]::IsWindow($hwnd)) {
    # A splash screen closed, or the app replaced its window: follow the next one for a while. 15 s while the
    # app's own process still runs (a splash screen handing over to the main window); 2 s when it has ended or the
    # window belonged to another instance, where a closed window means the user closed the app.
    if (-not $lostAt) { $lostAt = Get-Date }
    $next = Find-AppWindow
    $alive = Get-Process -Id $trackedPid -ErrorAction SilentlyContinue
    $grace = if ($alive -and -not $handedOver) { 15 } else { 2 }
    if ($next) { $hwnd = $next; $last = $null; $lostAt = $null; Track $hwnd }
    elseif (((Get-Date) - $lostAt).TotalSeconds -gt $grace) { break }
    Start-Sleep -Milliseconds 250
    continue
  }
  if (-not [W]::Resizable($hwnd)) {
    # Still on a splash screen (or a fixed-size window): switch when a resizable window of the app shows.
    $next = Find-AppWindow
    if ($next -and $next -ne $hwnd -and [W]::Resizable($next)) { $hwnd = $next; $last = $null; Track $hwnd }
  }
  if (Test-Path $recall) {
    $primary = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
    [W]::ShowWindow($hwnd, $SW_RESTORE) | Out-Null
    [W]::SetWindowPos($hwnd, [IntPtr]::Zero, $primary.X + 40, $primary.Y + 40,
      [Math]::Min($primary.Width - 80, 1280), [Math]::Min($primary.Height - 80, 800), $SWP_NOZORDER) | Out-Null
    Remove-Item $recall -ErrorAction SilentlyContinue
    "recalled" | Set-State
    $recalled = $true
    break
  }
  # A restored window is refitted when the monitor changes size, and when it no longer sits where it belongs (a drag
  # Windows started before the Linux window manager took it over may have shifted it). Minimized and maximized
  # windows are the IDD helper's (their state is mirrored to the Linux window). A resizable window fills the monitor;
  # a fixed-size one (a splash screen) is centred on it, keeping its size.
  $r = Get-SlotRect $Slot
  $wr = New-Object W+RECT
  if ($r -and [W]::GetWindowRect($hwnd, [ref]$wr) -and -not [W]::IsIconic($hwnd) -and -not [W]::IsZoomed($hwnd)) {
    if ($Crop) {
      # Keep the visible frame on the monitor: at the top left when it isn't inside, no larger than the monitor.
      $f = [W]::Frame($hwnd)
      $inside = $f.Left -ge $r.X -and $f.Top -ge $r.Y -and $f.Right -le $r.Right -and $f.Bottom -le $r.Bottom
      if (-not $inside) {
        $bl = $f.Left - $wr.Left; $bt = $f.Top - $wr.Top; $br = $wr.Right - $f.Right; $bb = $wr.Bottom - $f.Bottom
        $w = [Math]::Min($f.Right - $f.Left, $r.Width); $h = [Math]::Min($f.Bottom - $f.Top, $r.Height)
        [W]::SetWindowPos($hwnd, [IntPtr]::Zero, $r.X - $bl, $r.Y - $bt, $w + $bl + $br, $h + $bt + $bb, $SWP_NOZORDER) | Out-Null
        if (-not $last) { [W]::SetForegroundWindow($hwnd) | Out-Null }
        $last = $r
      }
    } else {
      $want = if ([W]::Resizable($hwnd)) { $r } else {
        $w = $wr.Right - $wr.Left; $h = $wr.Bottom - $wr.Top
        [Drawing.Rectangle]::new($r.X + [int](($r.Width - $w) / 2), $r.Y + [int](($r.Height - $h) / 2), $w, $h)
      }
      $off = $wr.Left -ne $want.X -or $wr.Top -ne $want.Y -or
             $wr.Right - $wr.Left -ne $want.Width -or $wr.Bottom - $wr.Top -ne $want.Height
      if ("$r" -ne "$last" -or $off) {
        [W]::SetWindowPos($hwnd, [IntPtr]::Zero, $want.X, $want.Y, $want.Width, $want.Height, $SWP_NOZORDER) | Out-Null
        if (-not $last) { [W]::SetForegroundWindow($hwnd) | Out-Null }
        $last = $r
      }
    }
  }
  Start-Sleep -Milliseconds 250
}
if (-not $recalled) { "exited" | Set-State }

# The app is gone; until the next launch takes this monitor (lookingglass.sh writes "starting", then the new
# launch-app.ps1 "running"), keep it empty: nobody sees it, and windows open there anyway (File Explorer, and many
# apps, reopen where their last window was). They are moved to the primary monitor, i.e. the Windows desktop.
$desktop = 'Progman', 'WorkerW', 'Shell_TrayWnd', 'Shell_SecondaryTrayWnd'
while ($true) {
  Start-Sleep -Milliseconds 500
  $s = try { [IO.File]::ReadAllText($state) } catch { continue }   # (the Linux side may be writing it)
  if ($s -notmatch '^(exited|recalled)') { break }
  $r = Get-SlotRect $Slot
  $primary = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
  if (-not $r -or $primary.IntersectsWith($r)) { continue }
  foreach ($h in [W]::Shown()) {
    if (-not [W]::Titled($h) -or [W]::IsIconic($h) -or $desktop -contains [W]::Class($h)) { continue }
    $f = [W]::Frame($h)
    if (-not $r.Contains([int](($f.Left + $f.Right) / 2), [int](($f.Top + $f.Bottom) / 2))) { continue }
    if ([W]::IsZoomed($h)) { [W]::ShowWindow($h, $SW_RESTORE) | Out-Null }
    $wr = New-Object W+RECT
    [void][W]::GetWindowRect($h, [ref]$wr)
    [W]::SetWindowPos($h, [IntPtr]::Zero, $primary.X + 40, $primary.Y + 40,
      [Math]::Min($wr.Right - $wr.Left, $primary.Width - 80), [Math]::Min($wr.Bottom - $wr.Top, $primary.Height - 80),
      $SWP_NOZORDER) | Out-Null
    "moved window $h ($([W]::Class($h)), pid $([W]::Pid($h))) from the empty app monitor to the primary one"
  }
}
