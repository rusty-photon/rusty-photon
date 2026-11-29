# Deletes the mount bridge's log files once they are older than $Days days:
# ASCOM Remote Server's trace and access logs, APCC Pro's logs and the AP V2
# driver's logs. Only files written since the bridge started on 2026-11-27
# are touched; logs from before it are left as they are. Every log stays on.
param([int]$Days = 14, [switch]$DryRun)

$since = [datetime]'2026-11-27'
$cutoff = (Get-Date).AddDays(-$Days)
$logDir = Join-Path $env:LOCALAPPDATA 'ASCOM Remote\Logs'
New-Item -ItemType Directory -Force -Path $logDir | Out-Null
$log = Join-Path $logDir 'log-cleanup.log'
function Write-Log([string]$Message) {
    Add-Content -Path $log -Value ('{0:yyyy-MM-dd HH:mm:ss} {1}' -f (Get-Date), $Message)
}

# Remote Server 7.0.1 writes each start's first day to its configured folder
# and every later day to the account's Documents\ASCOM, in dated folders.
$remoteParents = @(
    (Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'ASCOM'),
    $logDir
)
# A folder the cleanup expects and cannot find is named in its log, so a
# moved log folder does not pass for a quiet day.
$apccLogs = 'C:\ProgramData\Astro-Physics\APCC\Logs'
$driverLogs = 'C:\ProgramData\Astro-Physics\ASCOM\Logs'
foreach ($folder in $remoteParents + $apccLogs + $driverLogs) {
    if (-not (Test-Path -LiteralPath $folder)) { Write-Log "folder missing: $folder" }
}
$candidates = @()
$listErrors = [System.Collections.ArrayList]::new()
foreach ($parent in $remoteParents) {
    Get-ChildItem $parent -Directory -Filter 'Logs ????-??-??' -ErrorAction SilentlyContinue -ErrorVariable +listErrors | ForEach-Object {
        $candidates += Get-ChildItem $_.FullName -File -ErrorAction SilentlyContinue -ErrorVariable +listErrors |
            Where-Object { $_.Name -like 'ASCOM.Remote*.txt' -or $_.Name -like 'ASCOM.ServerAccessLog.*.txt' }
    }
}
$candidates += Get-ChildItem $apccLogs -File -Filter 'APCC-*.txt' -ErrorAction SilentlyContinue -ErrorVariable +listErrors
$candidates += Get-ChildItem $driverLogs -File -Filter 'AP_ASCOM_*.log' -ErrorAction SilentlyContinue -ErrorVariable +listErrors
# A folder that is there but cannot be listed is named too.
$listErrors | Where-Object { $_.CategoryInfo.Category -ne 'ObjectNotFound' } |
    ForEach-Object { Write-Log "could not list: $($_.Exception.Message)" }

# The driver's newest log belongs to its current connect, which may still
# hold it open whatever its age, so it is never deleted.
$newestDriverLog = Get-ChildItem $driverLogs -File -Filter 'AP_ASCOM_*.log' -ErrorAction SilentlyContinue |
    Sort-Object CreationTime -Descending | Select-Object -First 1
$old = $candidates | Where-Object {
    $_.LastWriteTime -ge $since -and $_.LastWriteTime -lt $cutoff -and $_.FullName -ne $newestDriverLog.FullName
}
$bytes = ($old | Measure-Object Length -Sum).Sum
if ($DryRun) {
    $old | ForEach-Object { 'would delete {0} ({1:N1} MB)' -f $_.FullName, ($_.Length / 1MB) }
    'would delete {0} files, {1:N1} MB' -f @($old).Count, ($bytes / 1MB)
    return
}
$deleted = 0
foreach ($f in $old) {
    try { Remove-Item -LiteralPath $f.FullName -Force -ErrorAction Stop; $deleted++ }
    catch { Write-Log "could not delete $($f.FullName): $($_.Exception.Message)" }
}
# A dated folder Remote Server left empty goes too.
foreach ($parent in $remoteParents) {
    Get-ChildItem $parent -Directory -Filter 'Logs ????-??-??' -ErrorAction SilentlyContinue |
        Where-Object { -not (Get-ChildItem $_.FullName -Force -ErrorAction SilentlyContinue) } |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue }
}
Write-Log ('deleted {0} of {1} files older than {2} days, {3:N1} MB' -f $deleted, @($old).Count, $Days, ($bytes / 1MB))
