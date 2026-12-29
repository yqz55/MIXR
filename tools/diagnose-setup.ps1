#Requires -Version 5.1
# 只读。将本脚本放在安装包旁，或传入 -Installer 指定本地 EXE。
param([string] $Installer)

# 避免打开共享目录、映射网络驱动器、链接或云占位文件。
function Get-SetupLocalPath([string] $Path) {
    if ([string]::IsNullOrWhiteSpace($Path) -or $Path -match '^[\\/]{2}') { throw 'path' }
    if (-not [IO.Path]::IsPathRooted($Path)) {
        if ($PWD.Provider.Name -ne 'FileSystem') { throw 'provider' }
        $Path = [IO.Path]::Combine($PWD.ProviderPath, $Path)
    }
    if ($Path -notmatch '^[a-z]:[\\/][^:]*$') { throw 'drive' }
    $full = [IO.Path]::GetFullPath($Path)
    $part = [IO.Path]::GetPathRoot($full)
    if ([IO.DriveInfo]::new($part).DriveType -notin 'Fixed', 'Removable', 'Ram') { throw 'local' }
    foreach ($segment in $full.Substring($part.Length).Split('\')) {
        if ($segment) {
            $part = [IO.Path]::Combine($part, $segment)
            if ([IO.File]::GetAttributes($part) -band ([IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::Offline)) {
                throw 'link'
            }
        }
    }
    return $full
}

function Write-SetupFileStatus {
    try {
        $file = $Installer
        if (-not $file) {
            $folder = Get-SetupLocalPath $PSScriptRoot
            $found = @(Get-ChildItem -LiteralPath $folder -File -Filter 'MIXR-*.exe' -ErrorAction Stop | Select-Object -First 2)
            if ($found.Count -ne 1) {
                Write-Output 'EXE  未找到唯一的 MIXR 安装包，请使用 -Installer 指定文件。'
                return
            }
            $file = $found[0].FullName
        }
        if ([IO.Path]::GetExtension($file) -ne '.exe') { throw 'extension' }
        $file = Get-SetupLocalPath $file
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256 -ErrorAction Stop).Hash
        if (-not $hash) { throw 'read' }
        Write-Output 'EXE  可读取'
    } catch {
        Write-Output 'EXE  无法读取，请检查本地路径和权限。'
        return
    }
    try {
        $sidecar = $file + '.sha256'
        if (-not [IO.File]::Exists($sidecar)) { $sidecar = [IO.Path]::ChangeExtension($file, '.sha256') }
        $sidecar = Get-SetupLocalPath $sidecar
        if ([IO.FileInfo]::new($sidecar).Length -gt 4096) { throw 'size' }
        $line = [IO.File]::ReadAllText($sidecar).Trim()
        if ($line -notmatch '\A([0-9a-f]{64})(?:[ \t]+[^\r\n]+)?\z') { throw 'format' }
        if ($hash -eq $Matches[1]) { Write-Output 'SHA-256  与校验文件一致' }
        else { Write-Output 'SHA-256  与校验文件不一致' }
    } catch {
        Write-Output 'SHA-256  未能核对，校验文件缺失、不可读或格式无效。'
    }
}

function Write-SetupPhase {
    try {
        $folder = Get-SetupLocalPath $env:TEMP
        $log = Get-ChildItem -LiteralPath $folder -File -Filter 'MIXR-Setup-*.log' -ErrorAction Stop |
            Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        if (-not $log) { Write-Output '启动阶段  未找到日志'; return }
        $path = Get-SetupLocalPath $log.FullName
        $stream = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
        try {
            # 只检查末尾 4 KiB，严格限定可输出的阶段词。
            $size = [int][Math]::Min(4096L, $stream.Length)
            $null = $stream.Seek(-$size, 'End')
            $buffer = [byte[]]::new($size)
            $count = $stream.Read($buffer, 0, $size)
            $tail = [Text.Encoding]::UTF8.GetString($buffer, 0, $count).TrimStart([char]0xfeff)
            $phases = [regex]::Matches($tail, '(?m)^phase=(start|controls|window|ready|checking|checked|installing|installed|failed|panic|exit)\r?$')
            if ($phases.Count) { Write-Output ('启动阶段  ' + $phases[$phases.Count - 1].Groups[1].Value) }
            else { Write-Output '启动阶段  最新日志没有可识别的阶段' }
        } finally { $stream.Dispose() }
    } catch { Write-Output '启动阶段  无法读取本地日志' }
}

function Write-SetupEvents {
    # 仅检查最近七天，每个本地通道最多读取 16 条候选记录。不展开消息或 XML。
    $channels = @{
        'Application' = @(33, 35, 59, 63, 78, 1000, 1001, 1002, 1026)
        'Microsoft-Windows-AppLocker/EXE and DLL' = @(8004)
        'Microsoft-Windows-CodeIntegrity/Operational' = @(3004, 3033, 3077)
        'Microsoft-Windows-Windows Defender/Operational' = @(1116, 1117, 1121)
    }
    $providers = @('Application Error', 'Application Hang', 'Windows Error Reporting', 'SideBySide',
        '.NET Runtime', 'Microsoft-Windows-AppLocker', 'Microsoft-Windows-CodeIntegrity', 'Microsoft-Windows-Windows Defender')
    $since = [DateTime]::Now.AddDays(-7)
    $unavailable = 0
    $hits = foreach ($channel in $channels.Keys) {
        try {
            $filter = @{ LogName = $channel; Id = $channels[$channel]; StartTime = $since }
            Get-WinEvent -FilterHashtable $filter -MaxEvents 16 -ErrorAction Stop | ForEach-Object {
                $record = $_
                try {
                    if ($record.ProviderName -in $providers) {
                        foreach ($property in $record.Properties) {
                            if ($property.Value -is [string] -and $property.Value -match '(?:^|[\\/\s"=])MIXR(?:-[\w.-]+)?(?: \(\d+\))?\.exe(?=$|[\s",;])') {
                                [pscustomobject]@{ Time = $record.TimeCreated; Provider = $record.ProviderName; Id = $record.Id }
                                break
                            }
                        }
                    }
                } finally { $record.Dispose() }
            }
        } catch {
            if ($_.FullyQualifiedErrorId -notlike 'NoMatchingEventsFound*') { $unavailable++ }
        }
    }
    if ($hits) {
        Write-Output 'MIXR 相关事件（最近 7 天，最多 5 条）'
        $hits | Sort-Object Time -Descending | Select-Object -First 5 | ForEach-Object {
            Write-Output ('{0:yyyy-MM-dd HH:mm:ss}  {1}  ID {2}' -f $_.Time, $_.Provider, $_.Id)
        }
    } elseif ($unavailable -lt $channels.Count) {
        Write-Output 'MIXR 相关事件  最近 7 天抽查未发现启动或策略错误'
    }
    if ($unavailable) { Write-Output ('事件通道  {0} 个不可读取' -f $unavailable) }
}

try {
    $os = Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction Stop
    $kind = if ($os.InstallationType -in 'Server', 'Server Core', 'Client', 'Nano Server') { $os.InstallationType } else { '' }
    $version = [version]::new($os.CurrentMajorVersionNumber, $os.CurrentMinorVersionNumber, $os.CurrentBuildNumber, $os.UBR)
    Write-Output ('系统  Windows {0} {1}' -f $kind, $version)
} catch { Write-Output '系统  无法读取 Windows 版本' }
$session = if (-not [Environment]::UserInteractive) { '非交互' }
    elseif ($env:SESSIONNAME -like 'RDP-*') { '远程桌面' }
    elseif ($env:SESSIONNAME -eq 'Console') { '控制台' }
    else { '其他交互会话' }
Write-Output ('会话  {0}，ID {1}' -f $session, [Diagnostics.Process]::GetCurrentProcess().SessionId)
Write-SetupFileStatus
Write-SetupPhase
Write-SetupEvents
