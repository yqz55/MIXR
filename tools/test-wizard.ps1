# Local smoke test for the debug-only simulated Windows Server wizard.
# This script intentionally accepts no executable, arguments or installation path.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$project = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$exe = Join-Path $project 'target\debug\MIXR-Setup.exe'
$images = Join-Path $project '.work\wizard-native-test\preview'
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Missing debug build at $exe" }
# Refuse stale non-preview builds before starting a process.
$pe = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe))
if (-not $pe.Contains('--server-preview') -or -not $pe.Contains('--preview') -or $pe.Contains('requireAdministrator')) {
    throw 'Expected a non-elevating debug build supporting --preview --server-preview.'
}
$pe = $null
[void][IO.Directory]::CreateDirectory($images)
Add-Type -AssemblyName System.Drawing
if (-not ('MixrPreviewTest' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
using System.ComponentModel;
public static class MixrPreviewTest {
    [StructLayout(LayoutKind.Sequential)]
    public struct Bounds { public int Left, Top, Right, Bottom; }
    delegate bool EnumProc(IntPtr hwnd, IntPtr unused);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc fn, IntPtr unused);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr hwnd, StringBuilder text, int len);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr hwnd, int id);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr hwnd, int cmd);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Bounds bounds);
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr ctx);
    [DllImport("user32.dll", SetLastError=true, EntryPoint="SendMessageTimeoutW")]
    static extern IntPtr Call(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp, uint flags, uint ms, out IntPtr result);
    public static IntPtr Find(int pid) {
        int count = 0;
        IntPtr found = IntPtr.Zero;
        var cls = new StringBuilder(128);
        EnumWindows(delegate(IntPtr h, IntPtr unused) {
            int owner;
            GetWindowThreadProcessId(h, out owner);
            if (owner == pid && GetClassName(h, cls, cls.Capacity) > 0 && cls.ToString() == "MIXR.Native.Setup") {
                found = h; ++count;
            }
            return true;
        }, IntPtr.Zero);
        if (count > 1) throw new InvalidOperationException("Multiple wizard HWNDs in preview process.");
        return found;
    }
    public static long Send(IntPtr hwnd, uint message, int wp, IntPtr lp) {
        IntPtr result;
        if (hwnd == IntPtr.Zero) throw new InvalidOperationException("Missing control.");
        if (Call(hwnd, message, (IntPtr)wp, lp, 2, 3000, out result) == IntPtr.Zero)
            throw new Win32Exception(Marshal.GetLastWin32Error(), "Preview control failed to respond.");
        return result.ToInt64();
    }
    public static string Read(IntPtr hwnd) {
        const int size=8192;
        IntPtr data=Marshal.AllocHGlobal(size*2);
        try {
            int length=(int)Send(hwnd, 0x0D, size, data); // WM_GETTEXT
            return Marshal.PtrToStringUni(data, length);
        } finally { Marshal.FreeHGlobal(data); }
    }
    public static void Write(IntPtr hwnd, string text) {
        IntPtr data=Marshal.StringToHGlobalUni(text);
        try {
            if (Send(hwnd, 0x0C, 0, data) == 0) throw new InvalidOperationException("WM_SETTEXT failed.");
        } finally { Marshal.FreeHGlobal(data); }
    }
}
'@
}

function Assert-Preview([bool]$Okay, [string]$Reason) {
    if (-not $Okay) { throw $Reason }
}
function Get-PreviewControl([int]$Id) { [MixrPreviewTest]::GetDlgItem($wizard, $Id) }
function Test-PreviewVisible([int]$Id) { [MixrPreviewTest]::IsWindowVisible((Get-PreviewControl $Id)) }
function Test-PreviewEnabled([int]$Id) {
    (Test-PreviewVisible $Id) -and [MixrPreviewTest]::IsWindowEnabled((Get-PreviewControl $Id))
}
function Read-PreviewText([int]$Id) { [MixrPreviewTest]::Read((Get-PreviewControl $Id)) }
function Read-PreviewCheck([int]$Id) {
    [MixrPreviewTest]::Send((Get-PreviewControl $Id), 0x00F0, 0, [IntPtr]::Zero) # BM_GETCHECK
}
function Assert-PreviewWindow {
    Assert-Preview (-not $proc.HasExited) 'Preview exited before Finish.'
    Assert-Preview ([MixrPreviewTest]::Find($proc.Id) -eq $wizard) 'Wizard was closed or replaced.'
    Assert-Preview ([MixrPreviewTest]::IsWindowVisible($wizard)) 'Wizard disappeared.'
}
function Wait-PreviewState([string]$Name, [scriptblock]$Ready) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-PreviewWindow
        if (& $Ready) { return }
        Start-Sleep -Milliseconds 15
    } while ($watch.ElapsedMilliseconds -lt 8000)
    throw "$Name timed out. Title=$(Read-PreviewText 10) Next=$(Read-PreviewText 1) Error=$(Read-PreviewText 43) Report=$(Read-PreviewText 32)"
}
function Invoke-PreviewButton([int]$Id) {
    Assert-PreviewWindow
    Assert-Preview (Test-PreviewEnabled $Id) "Control $Id is unavailable."
    [void][MixrPreviewTest]::Send((Get-PreviewControl $Id), 0x00F5, 0, [IntPtr]::Zero) # BM_CLICK
}
function Set-PreviewLanguage([int]$Index, [string]$Next) {
    Assert-PreviewWindow
    $combo = Get-PreviewControl 22
    $selected = [MixrPreviewTest]::Send($combo, 0x014E, $Index, [IntPtr]::Zero) # CB_SETCURSEL
    Assert-Preview ($selected -eq $Index) "Language selection failed ($Index)"
    [void][MixrPreviewTest]::Send($wizard, 0x0111, 0x10016, $combo) # WM_COMMAND, CBN_SELCHANGE=1, LANG=22
    Wait-PreviewState "language $Index" { (Read-PreviewText 1) -match $Next }
    Assert-Preview ([MixrPreviewTest]::Send($combo, 0x147, 0, [IntPtr]::Zero) -eq $Index) 'Selected language was reset.'
}
function Save-PreviewPage([string]$FileName) {
    Assert-PreviewWindow
    $bounds = New-Object 'MixrPreviewTest+Bounds'
    Assert-Preview ([MixrPreviewTest]::GetWindowRect($wizard, [ref]$bounds)) 'GetWindowRect failed.'
    $width = $bounds.Right - $bounds.Left
    $height = $bounds.Bottom - $bounds.Top
    Assert-Preview (($width -gt 300) -and ($height -gt 200)) 'Unexpected wizard dimensions.'
    $bitmap = [Drawing.Bitmap]::new($width, $height, [Drawing.Imaging.PixelFormat]::Format24bppRgb)
    try {
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        try {
            $dc = $graphics.GetHdc()
            try { Assert-Preview ([MixrPreviewTest]::PrintWindow($wizard, $dc, 2)) 'PrintWindow failed.' }
            finally { $graphics.ReleaseHdc($dc) }
        } finally { $graphics.Dispose() }
        $bitmap.Save((Join-Path $images "$FileName.png"), [Drawing.Imaging.ImageFormat]::Png)
    } finally { $bitmap.Dispose() }
    Write-Output "$FileName HWND=$wizard $($width)x$height $(Read-PreviewText 10)"
}

$proc = $null
$wizard = [IntPtr]::Zero
$oldDpi = [MixrPreviewTest]::SetThreadDpiAwarenessContext([IntPtr](-4))
try {
    $previousTemp = $env:TEMP
    $previousTmp = $env:TMP
    try {
        $env:TEMP = $images
        $env:TMP = $images
        $proc = Start-Process -FilePath $exe -ArgumentList '--preview','--server-preview' -WorkingDirectory $project -WindowStyle Hidden -PassThru
    } finally {
        $env:TEMP = $previousTemp
        $env:TMP = $previousTmp
    }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    do {
        Assert-Preview (-not $proc.HasExited) 'The preview process exited during startup.'
        $wizard = [MixrPreviewTest]::Find($proc.Id)
        if ($wizard -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 20
    } while ($watch.ElapsedMilliseconds -lt 10000)
    Assert-Preview ($wizard -ne [IntPtr]::Zero) 'MIXR.Native.Setup not found in debug process.'
    # STARTF_USESHOWWINDOW may suppress the first ShowWindow call in the debug host.
    if (-not [MixrPreviewTest]::IsWindowVisible($wizard)) {
        [void][MixrPreviewTest]::ShowWindowAsync($wizard, 4)
        for ($i = 0; $i -lt 100 -and -not [MixrPreviewTest]::IsWindowVisible($wizard); $i++) {
            Start-Sleep -Milliseconds 20
        }
    }
    Wait-PreviewState 'language' { (Test-PreviewEnabled 22) -and (Test-PreviewEnabled 1) -and (Read-PreviewText 1) }
    $initialLanguage = [MixrPreviewTest]::Send((Get-PreviewControl 22), 0x147, 0, [IntPtr]::Zero)
    Assert-Preview (($initialLanguage -in 0,1) -and ((Read-PreviewText 1) -match '下一步')) 'Expected Simplified Chinese initially.'
    Save-PreviewPage '01'
    Set-PreviewLanguage 2 'Next'
    Save-PreviewPage '01-en'
    Set-PreviewLanguage 1 '下一步'
    Invoke-PreviewButton 1

    Wait-PreviewState 'destination' { (Test-PreviewEnabled 23) -and (Test-PreviewEnabled 24) -and (Test-PreviewEnabled 3) }
    Assert-Preview (-not (Test-PreviewVisible 22)) 'Language selector is still visible on the destination page.'
    Assert-Preview (-not [string]::IsNullOrWhiteSpace((Read-PreviewText 23))) 'The default destination is blank.'
    Invoke-PreviewButton 24
    Wait-PreviewState 'embedded folder picker' { (Test-PreviewVisible 39) -and (Test-PreviewEnabled 3) -and (Test-PreviewVisible 38) }
    Wait-PreviewState 'folder listing' { (Test-PreviewEnabled 38) -or (Test-PreviewEnabled 1) -or (Read-PreviewText 43) }
    Save-PreviewPage '02-folders'
    Invoke-PreviewButton 3
    Wait-PreviewState 'back to destination' { (Test-PreviewEnabled 23) -and (Test-PreviewEnabled 24) }
    [MixrPreviewTest]::Write((Get-PreviewControl 23), '..\bad')
    Invoke-PreviewButton 1
    Wait-PreviewState 'invalid destination' { (Read-PreviewText 43) -and (Test-PreviewEnabled 23) }
    $destination = 'D:\Apps\测试\MIXR'
    [MixrPreviewTest]::Write((Get-PreviewControl 23), $destination)
    Assert-Preview ((Read-PreviewText 23) -ceq $destination) 'Unicode destination was changed.'
    Invoke-PreviewButton 3
    Wait-PreviewState 'back to language' { Test-PreviewEnabled 22 }
    Assert-Preview ([MixrPreviewTest]::Send((Get-PreviewControl 22), 0x147, 0, [IntPtr]::Zero) -eq 1) 'Language did not persist.'
    Invoke-PreviewButton 1
    Wait-PreviewState 'return to destination' { (Test-PreviewEnabled 23) -and (Test-PreviewEnabled 1) }
    Assert-Preview ((Read-PreviewText 23) -ceq $destination) 'Destination was lost on Back/Next.'
    Save-PreviewPage '02'
    Invoke-PreviewButton 1

    Wait-PreviewState 'options' { (Test-PreviewEnabled 25) -and (Test-PreviewEnabled 26) -and (Test-PreviewEnabled 27) -and (Test-PreviewVisible 28) }
    Assert-Preview ((Read-PreviewCheck 28) -eq 0) 'Display components must default to off on Server.'
    [MixrPreviewTest]::Write((Get-PreviewControl 25), '    ')
    Invoke-PreviewButton 1
    Wait-PreviewState 'empty device name' { (Read-PreviewText 43) -and (Test-PreviewEnabled 25) }
    $sampleName = 'MIXR-预览'
    [MixrPreviewTest]::Write((Get-PreviewControl 25), $sampleName)
    Assert-Preview ((Read-PreviewText 25) -ceq $sampleName) 'Device name did not update.'
    foreach ($id in @(26,27)) {
        $initial = Read-PreviewCheck $id
        Invoke-PreviewButton $id
        Wait-PreviewState "toggle $id" { (Read-PreviewCheck $id) -ne $initial }
        Invoke-PreviewButton $id
        Wait-PreviewState "restore $id" { (Read-PreviewCheck $id) -eq $initial }
    }
    Invoke-PreviewButton 3
    Wait-PreviewState 'destination after options' { Test-PreviewEnabled 23 }
    Invoke-PreviewButton 1
    Wait-PreviewState 'options restored' { (Test-PreviewEnabled 25) -and ((Read-PreviewText 25) -ceq $sampleName) }
    Save-PreviewPage '03'
    Invoke-PreviewButton 1
    Wait-PreviewState 'preflight' { Test-PreviewVisible 31 }
    Save-PreviewPage '04'
    Wait-PreviewState 'review' { (Test-PreviewVisible 30) -and (Test-PreviewEnabled 1) -and (Read-PreviewText 30) }
    $summary = Read-PreviewText 30
    Assert-Preview ($summary.Contains($destination)) 'Summary missing the selected path.'
    Assert-Preview ($summary.Contains($sampleName)) 'Summary missing the device name.'
    Save-PreviewPage '05'
    Invoke-PreviewButton 1
    Wait-PreviewState 'simulated install' { (Test-PreviewVisible 31) -and (Test-PreviewVisible 32) -and (-not (Test-PreviewVisible 30)) }
    Wait-PreviewState 'progress' { [MixrPreviewTest]::Send((Get-PreviewControl 31), 0x408, 0, [IntPtr]::Zero) -ge 35 } # PBM_GETPOS
    Assert-Preview (-not (Test-PreviewEnabled 3)) 'Back should be disabled while installing.'
    Assert-Preview (-not (Test-PreviewEnabled 2)) 'Cancel should be disabled during installation.'
    [void][MixrPreviewTest]::Send($wizard,0x0010,0,[IntPtr]::Zero) # WM_CLOSE during simulated work
    Start-Sleep -Milliseconds 80
    Save-PreviewPage '06'
    Wait-PreviewState 'completion' { (Test-PreviewVisible 33) -and (Test-PreviewEnabled 1) -and ((Read-PreviewText 1) -match '完成') }
    Save-PreviewPage '07'
    if ((Read-PreviewCheck 33) -eq 1) {
        Invoke-PreviewButton 33
        Wait-PreviewState 'disable launch' { (Read-PreviewCheck 33) -eq 0 }
    }
    Invoke-PreviewButton 1
    Assert-Preview ($proc.WaitForExit(5000)) 'Preview did not exit after Finish.'
    Assert-Preview ($proc.ExitCode -eq 0) "Preview returned $($proc.ExitCode)."
    Write-Output "PASS pid=$($proc.Id) hwnd=$wizard images=$images"
} finally {
    if ($null -ne $proc) {
        # Only the process launched above. Never close a pre-existing MIXR window.
        if (-not $proc.HasExited) { $proc.Kill(); [void]$proc.WaitForExit(3000) }
        $proc.Dispose()
    }
    if ($oldDpi -ne [IntPtr]::Zero) { [void][MixrPreviewTest]::SetThreadDpiAwarenessContext($oldDpi) }
}
