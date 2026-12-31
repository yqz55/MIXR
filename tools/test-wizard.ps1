# Local smoke test for the debug-only simulated Windows Server wizard.
# Only fixed debug scenarios are allowed. No executable or path can be supplied.
param([switch]$MissingIdentity, [switch]$WithDisplay, [switch]$RebootRequired, [switch]$Upgrade, [switch]$AudioUnavailable)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$project = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$exe = Join-Path $project 'target\debug\MIXR-Setup.exe'
$images = Join-Path $project '.work\wizard-native-test\preview'
$previewArguments = @('--preview', '--server-preview')
if ($MissingIdentity) {
    $images = Join-Path $project '.work\wizard-native-test\missing-identity'
    $previewArguments += '--missing-identity'
}
if ($WithDisplay) { $images += '-display' }
if ($Upgrade) {
    $images += '-upgrade'
    $previewArguments += '--upgrade'
}
if ($RebootRequired) {
    $images += '-reboot'
    $previewArguments += '--reboot-required'
}
if ($AudioUnavailable) {
    $images += '-audio-unavailable'
    $previewArguments += '--audio-unavailable'
}
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Missing debug build at $exe" }
# Refuse stale non-preview builds before starting a process.
$pe = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe))
if (-not $pe.Contains('--server-preview') -or -not $pe.Contains('--preview') -or $pe.Contains('requireAdministrator')) {
    throw 'Expected a non-elevating debug build supporting --preview --server-preview.'
}
if ($MissingIdentity -and -not $pe.Contains('--missing-identity')) {
    throw 'Rebuild the debug installer before testing the missing identity scenario.'
}
if ($RebootRequired -and -not $pe.Contains('--reboot-required')) {
    throw 'Rebuild the debug installer before testing the driver restart notice.'
}
if ($AudioUnavailable -and -not $pe.Contains('--audio-unavailable')) {
    throw 'Rebuild the debug installer before testing the audio service notice.'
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
        int size=checked((int)Send(hwnd, 0x0E, 0, IntPtr.Zero) + 1); // WM_GETTEXTLENGTH, including long license documents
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
    if (-not $script:accepted) {
        Assert-Preview (-not (Test-PreviewVisible 31)) 'Installation progress appeared before license acceptance.'
        Assert-Preview (-not (Test-PreviewVisible 32)) 'Installation log appeared before license acceptance.'
    } elseif (Test-PreviewVisible 31) {
        Assert-Preview (-not (Test-PreviewVisible 30)) 'License review appeared during installation.'
        Assert-Preview (-not (Test-PreviewVisible 44)) 'Identity confirmation appeared during installation.'
        $progress = [MixrPreviewTest]::Send((Get-PreviewControl 31), 0x408, 0, [IntPtr]::Zero) # PBM_GETPOS
        Assert-Preview ($progress -ge $script:lastProgress) 'Installation progress moved backwards.'
        $script:lastProgress = $progress
    }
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
function Wait-InlineCheck {
    Wait-PreviewState 'inline preflight on options page' {
        (Test-PreviewVisible 25) -and (-not (Test-PreviewEnabled 25)) -and
        (-not (Test-PreviewEnabled 28)) -and (Read-PreviewText 29).Contains('正在检查') -and
        (-not (Test-PreviewEnabled 1)) -and (-not (Test-PreviewEnabled 3)) -and (Test-PreviewEnabled 2)
    }
}
function Select-ReviewSection([int]$Index) {
    $combo = Get-PreviewControl 46
    $edit = Get-PreviewControl 30
    $selected = [MixrPreviewTest]::Send($combo, 0x014E, $Index, [IntPtr]::Zero) # CB_SETCURSEL
    Assert-Preview ($selected -eq $Index) "Section selection failed ($Index)"
    $offset = [MixrPreviewTest]::Send($combo, 0x0150, $Index, [IntPtr]::Zero) # CB_GETITEMDATA
    $line = [MixrPreviewTest]::Send($edit, 0x00C9, $offset, [IntPtr]::Zero) # EM_LINEFROMCHAR
    [void][MixrPreviewTest]::Send($wizard, 0x0111, 0x1002E, $combo) # WM_COMMAND, CBN_SELCHANGE=1, SECTION=46
    Wait-PreviewState "jump to license section $Index" {
        [MixrPreviewTest]::Send($edit, 0x00CE, 0, [IntPtr]::Zero) -eq $line # EM_GETFIRSTVISIBLELINE
    }
}
function Wait-IdentityPrompt {
    Wait-PreviewState 'explicit new registration consent' {
        (Test-PreviewEnabled 44) -and (Test-PreviewEnabled 3) -and (Test-PreviewEnabled 2) -and
        (Read-PreviewText 44).Contains('作为新设备登记') -and (-not (Test-PreviewVisible 31)) -and
        (-not (Test-PreviewEnabled 1)) -and ((Read-PreviewCheck 44) -eq 0)
    }
    Assert-Preview ((Read-PreviewCheck 44) -eq 0) 'Consent must start unchecked, including after Back.'
    Assert-Preview (-not (Test-PreviewEnabled 1)) 'Next must stay disabled until explicit consent.'
    Assert-Preview (-not (Test-PreviewVisible 30)) 'Review appeared before consent.'
}
function Confirm-NewRegistration {
    Invoke-PreviewButton 44
    Wait-PreviewState 'consent checked' { ((Read-PreviewCheck 44) -eq 1) -and (Test-PreviewEnabled 1) }
    Invoke-PreviewButton 1
    Wait-PreviewState 'new registration review' {
        (Test-PreviewVisible 30) -and (Test-PreviewEnabled 1) -and
        (Read-PreviewText 30).Contains('作为新设备登记') -and (-not (Test-PreviewVisible 44))
    }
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
$script:accepted = $false
$script:lastProgress = 0
$oldDpi = [MixrPreviewTest]::SetThreadDpiAwarenessContext([IntPtr](-4))
try {
    $previousTemp = $env:TEMP
    $previousTmp = $env:TMP
    try {
        $env:TEMP = $images
        $env:TMP = $images
        $proc = Start-Process -FilePath $exe -ArgumentList $previewArguments -WorkingDirectory $project -WindowStyle Hidden -PassThru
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
    if ($Upgrade) {
        Assert-Preview ((Read-PreviewText 41).Contains('自动关闭 MIXR')) 'Missing auto-close warning for an upgrade.'
    }
    Invoke-PreviewButton 1

    Wait-PreviewState 'destination' { (Test-PreviewEnabled 23) -and (Test-PreviewVisible 24) -and (Test-PreviewEnabled 3) }
    Assert-Preview (-not (Test-PreviewVisible 22)) 'Language selector is still visible on the destination page.'
    Assert-Preview (-not [string]::IsNullOrWhiteSpace((Read-PreviewText 23))) 'The default destination is blank.'
    if ($Upgrade) {
        Assert-Preview (-not (Test-PreviewEnabled 24)) 'Setup must retain the installed path during an upgrade.'
        $destination = Read-PreviewText 23
    } else {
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
    }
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
    if ($WithDisplay) {
        Invoke-PreviewButton 28
        Wait-PreviewState 'display selected' { (Read-PreviewCheck 28) -eq 1 }
    }
    Save-PreviewPage '03'
    Invoke-PreviewButton 1
    Wait-InlineCheck
    Save-PreviewPage '04'
    if ($MissingIdentity) {
        Wait-IdentityPrompt
        Wait-PreviewState 'recovery notice' {
            (Test-PreviewVisible 41) -and (Read-PreviewText 41).Contains('证书') -and
            (Test-PreviewVisible 29) -and (Read-PreviewText 29).Contains('MIXR-System\Backups') -and
            (Test-PreviewVisible 45) -and (Read-PreviewText 45).Contains('名册') -and (Read-PreviewText 45).Contains('IP')
        }
        Save-PreviewPage '04-identity'
        # Test keyboard/default-action routing even while the Next button is disabled.
        [void][MixrPreviewTest]::Send($wizard,0x0111,1,(Get-PreviewControl 1)) # WM_COMMAND IDOK
        Start-Sleep -Milliseconds 100
        Wait-IdentityPrompt
        Invoke-PreviewButton 44
        Wait-PreviewState 'enable Next' { Test-PreviewEnabled 1 }
        Invoke-PreviewButton 44
        Wait-PreviewState 'withdraw consent' { -not (Test-PreviewEnabled 1) }
        Wait-IdentityPrompt

        Confirm-NewRegistration
        Invoke-PreviewButton 3
        Wait-IdentityPrompt
        Invoke-PreviewButton 44
        Wait-PreviewState 'consent before recheck' { Test-PreviewEnabled 1 }
        Invoke-PreviewButton 3
        Wait-PreviewState 'back to settings' { (Test-PreviewEnabled 25) -and (-not (Test-PreviewVisible 44)) }
        Assert-Preview ((Read-PreviewText 25) -ceq $sampleName) 'Device name changed during recovery navigation.'
        Invoke-PreviewButton 1
        Wait-InlineCheck
        Wait-IdentityPrompt
        Confirm-NewRegistration
    }
    Wait-PreviewState 'review' {
        (Test-PreviewVisible 30) -and (Test-PreviewEnabled 46) -and
        (Test-PreviewEnabled 1) -and (Read-PreviewText 1).Contains('同意并安装') -and (Read-PreviewText 30)
    }
    $summary = Read-PreviewText 30
    Assert-Preview ($summary.Contains('作为新设备登记') -eq $MissingIdentity.IsPresent) 'Review does not match the selected registration mode.'
    Assert-Preview ($summary.Contains($destination)) 'Summary missing the selected path.'
    Assert-Preview ($summary.Contains($sampleName)) 'Summary missing the device name.'
    foreach ($notice in @('自动关闭 MIXR', '当前会话和文件传输会中断', '自动安装并启用 VB-CABLE', 'Mixr 虚拟设备', '只有你在会话中主动开启转发时', '临时切换被控端的默认输入', '临时静音被控端的默认输出', 'VB-Audio', 'www.vb-cable.com', '捐赠软件', '欢迎捐赠', 'https://vb-audio.com/Services/licensing.htm', 'LICENSE AGREEMENT FOR END-USER', 'Prebuilt Binaries License', 'GNU AFFERO GENERAL PUBLIC LICENSE', '<https://www.gnu.org/licenses/>.')) {
        Assert-Preview ($summary.Contains($notice)) "Missing disclosure or license text: $notice"
    }
    $licenses = Read-PreviewText 11
    foreach ($component in @('AGPL-3.0-only', 'VB-CABLE', 'Wintun')) {
        Assert-Preview ($licenses.Contains($component)) "Missing component in review header: $component"
    }
    Assert-Preview ($licenses.Contains('Amyuni') -eq $WithDisplay.IsPresent) 'Display license header does not match display selection.'
    Assert-Preview ($summary.Contains('Amyuni Technologies Inc.') -eq $WithDisplay.IsPresent) 'Display license does not match display selection.'
    $sections = [MixrPreviewTest]::Send((Get-PreviewControl 46), 0x0146, 0, [IntPtr]::Zero) # CB_GETCOUNT
    Assert-Preview ($sections -eq (4 + [int]$WithDisplay.IsPresent)) 'Unexpected number of review sections.'
    Save-PreviewPage '05'
    for ($index = 1; $index -lt $sections; $index++) {
        Select-ReviewSection $index
        if ($index -eq 1) { Save-PreviewPage '05-cable' }
    }
    Select-ReviewSection 0
    $script:accepted = $true
    Invoke-PreviewButton 1
    Wait-PreviewState 'simulated install' { (Test-PreviewVisible 31) -and (Test-PreviewVisible 32) -and (-not (Test-PreviewVisible 30)) }
    Wait-PreviewState 'progress' { [MixrPreviewTest]::Send((Get-PreviewControl 31), 0x408, 0, [IntPtr]::Zero) -ge 35 } # PBM_GETPOS
    Assert-Preview (-not (Test-PreviewEnabled 3)) 'Back should be disabled while installing.'
    Assert-Preview (-not (Test-PreviewEnabled 2)) 'Cancel should be disabled during installation.'
    [void][MixrPreviewTest]::Send($wizard,0x0010,0,[IntPtr]::Zero) # WM_CLOSE during simulated work
    Start-Sleep -Milliseconds 80
    Save-PreviewPage '06'
    Wait-PreviewState 'single installation progress reaches 100' { $script:lastProgress -eq 100 }
    $report = Read-PreviewText 32
    Assert-Preview ($report.Contains('关闭 MIXR') -and $report.Contains('配置 Mixr 虚拟设备（VB-CABLE）')) 'Expected automatic close and virtual device setup.'
    Wait-PreviewState 'completion' { (Test-PreviewVisible 33) -and (Test-PreviewEnabled 1) -and ((Read-PreviewText 1) -match '完成') }
    Assert-Preview ((Test-PreviewVisible 45) -eq ($RebootRequired -or $AudioUnavailable)) 'Unexpected audio status notice.'
    if ($RebootRequired -or $AudioUnavailable) {
        $notice = Read-PreviewText 45
        Assert-Preview ($notice.Contains('Mixr 虚拟设备')) 'Missing virtual audio device instructions.'
        Assert-Preview ($notice.Contains('重启电脑') -eq $RebootRequired.IsPresent) 'Incorrect driver restart instructions.'
        Assert-Preview ($notice.Contains('Windows 音频服务不可用') -eq $AudioUnavailable.IsPresent) 'Incorrect Windows Audio status.'
        Assert-Preview ($notice.Contains('恢复服务') -eq $AudioUnavailable.IsPresent) 'Incorrect audio service instructions.'
    }
    if ($MissingIdentity) {
        Wait-PreviewState 'backup location' { (Test-PreviewVisible 42) -and (Read-PreviewText 42).Contains('MIXR-System\Backups') }
    } else {
        Assert-Preview (-not (Test-PreviewVisible 44)) 'A normal install must not show recovery consent.'
    }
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
