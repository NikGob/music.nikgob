<#
.SYNOPSIS
    Inspects target/ disk usage and safely cleans incremental caches and stale build artifacts.

.DESCRIPTION
    Prints a size breakdown of target/, then removes:
      - Default: incremental caches (target/*/incremental), stale test executables/PDBs/ILKs
        under target/debug/deps, superseded workspace crate hashes under target/debug/deps,
        and target/nextest.
      - -IncrementalOnly: only incremental cache directories under target/.
      - -StaleHours <N>: in addition to default cleanup, removes hashed files under
        target/*/deps and target/*/build not modified in the last <N> hours.
      - -IncludeDist: also removes target/dist and cross-compile target directories
        (e.g. target/aarch64-linux-android).
      - -All: all build artifacts under target/, skipping any files belonging to a
        currently running nikgob.exe process.

    Never kills or stops a running nikgob.exe process.

.PARAMETER IncrementalOnly
    Only remove incremental compilation cache directories.

.PARAMETER All
    Remove all build artifacts under target/ (while preserving a running nikgob.exe).

.PARAMETER IncludeDist
    Also remove release distribution (target/dist) and cross-compile target directories.

.PARAMETER StaleHours
    Remove hashed artifacts in deps/ and build/ older than this many hours (0 disables).

.PARAMETER DryRun
    Report what would be deleted without removing any files.

.PARAMETER TargetDir
    Path to the Cargo target directory. Defaults to <repo-root>\target.
#>
[CmdletBinding()]
param(
    [switch]$IncrementalOnly,
    [switch]$All,
    [switch]$IncludeDist,
    [double]$StaleHours = 0,
    [switch]$DryRun,
    [string]$TargetDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($IncrementalOnly -and ($All -or $IncludeDist -or $StaleHours -gt 0)) {
    throw "Cannot combine -IncrementalOnly with -All, -IncludeDist, or -StaleHours."
}

if ($StaleHours -lt 0) {
    throw "-StaleHours must be non-negative."
}

if (-not $TargetDir) {
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $TargetDir = Join-Path $repoRoot 'target'
}

if (-not (Test-Path -LiteralPath $TargetDir)) {
    Write-Host "Target directory does not exist: $TargetDir"
    exit 0
}

$TargetDir = (Resolve-Path -LiteralPath $TargetDir).Path

function Format-Size([long]$Bytes) {
    if ($Bytes -ge 1GB) { return '{0:N2} GB' -f ($Bytes / 1GB) }
    if ($Bytes -ge 1MB) { return '{0:N1} MB' -f ($Bytes / 1MB) }
    if ($Bytes -ge 1KB) { return '{0:N1} KB' -f ($Bytes / 1KB) }
    return "$Bytes B"
}

function Get-DirBytes([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return 0L }
    [long]$total = 0
    foreach ($f in (Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue)) {
        $total += $f.Length
    }
    return $total
}

function Get-RunningNikgobPaths {
    $paths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($proc in @(Get-Process -Name 'nikgob' -ErrorAction SilentlyContinue)) {
        try {
            if ($proc.Path) {
                [void]$paths.Add($proc.Path)
                $pdb = [System.IO.Path]::ChangeExtension($proc.Path, '.pdb')
                if ($pdb) { [void]$paths.Add($pdb) }
            }
        } catch {
            # Ignore inaccessible process metadata.
        }
    }
    return , $paths
}

$runningPaths = Get-RunningNikgobPaths
$nikgobRunning = @(Get-Process -Name 'nikgob' -ErrorAction SilentlyContinue).Count -gt 0
if ($nikgobRunning) {
    Write-Host "Note: nikgob.exe is currently running; its binary will not be killed or touched." -ForegroundColor Yellow
}

$totalBefore = Get-DirBytes $TargetDir
Write-Host ""
Write-Host "Target breakdown: $TargetDir ($(Format-Size $totalBefore))" -ForegroundColor Cyan

$topEntries = @(Get-ChildItem -LiteralPath $TargetDir -Directory -Force -ErrorAction SilentlyContinue |
    ForEach-Object {
        [PSCustomObject]@{
            Name  = $_.Name
            Bytes = Get-DirBytes $_.FullName
        }
    } | Sort-Object Bytes -Descending)

foreach ($entry in $topEntries) {
    Write-Host ("  {0,-24} {1,10}" -f $entry.Name, (Format-Size $entry.Bytes))
}

$debugDir = Join-Path $TargetDir 'debug'
if (Test-Path -LiteralPath $debugDir) {
    $incBytes = Get-DirBytes (Join-Path $debugDir 'incremental')
    $depsDir = Join-Path $debugDir 'deps'
    $depsExeBytes = 0L
    $depsPdbBytes = 0L
    $depsIlkBytes = 0L
    $depsLibBytes = 0L
    if (Test-Path -LiteralPath $depsDir) {
        foreach ($f in (Get-ChildItem -LiteralPath $depsDir -File -ErrorAction SilentlyContinue)) {
            switch ($f.Extension.ToLowerInvariant()) {
                '.exe'   { $depsExeBytes += $f.Length }
                '.pdb'   { $depsPdbBytes += $f.Length }
                '.ilk'   { $depsIlkBytes += $f.Length }
                '.rlib'  { $depsLibBytes += $f.Length }
                '.rmeta' { $depsLibBytes += $f.Length }
            }
        }
    }
    Write-Host ("    debug/incremental      {0,10}" -f (Format-Size $incBytes))
    Write-Host ("    debug/deps (rlib+rmeta){0,10}" -f (Format-Size $depsLibBytes))
    Write-Host ("    debug/deps (*.exe)     {0,10}" -f (Format-Size $depsExeBytes))
    Write-Host ("    debug/deps (*.pdb)     {0,10}" -f (Format-Size $depsPdbBytes))
    if ($depsIlkBytes -gt 0) {
        Write-Host ("    debug/deps (*.ilk)     {0,10}" -f (Format-Size $depsIlkBytes))
    }
}
Write-Host ""

$script:plannedBytes = 0L
$script:skippedLocked = 0

function Remove-SafePath([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    if ($null -ne $runningPaths -and $runningPaths.Contains($Path)) {
        Write-Host "  Skipping running binary: $Path" -ForegroundColor Yellow
        $script:skippedLocked++
        return
    }
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return }

    if ($item.PSIsContainer) {
        $size = Get-DirBytes $Path
        $script:plannedBytes += $size
        if ($DryRun) {
            Write-Host ("  [DryRun] Remove dir  {0} ({1})" -f $Path, (Format-Size $size))
            return
        }
        try {
            Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction Stop
        } catch {
            # Fall back to deleting unlocked children if a running process holds one file.
            Get-ChildItem -LiteralPath $Path -Force -ErrorAction SilentlyContinue | ForEach-Object {
                Remove-SafePath $_.FullName
            }
        }
    } else {
        $script:plannedBytes += [long]$item.Length
        if ($DryRun) {
            Write-Host ("  [DryRun] Remove file {0} ({1})" -f $Path, (Format-Size $item.Length))
            return
        }
        try {
            Remove-Item -LiteralPath $Path -Force -ErrorAction Stop
        } catch {
            $script:skippedLocked++
        }
    }
}

function Remove-SupersededWorkspaceDeps([string]$DepsDir) {
    if (-not (Test-Path -LiteralPath $DepsDir)) { return }
    $groups = @{}
    foreach ($f in (Get-ChildItem -LiteralPath $DepsDir -File -ErrorAction SilentlyContinue)) {
        if ($f.Extension -notin @('.rlib', '.rmeta', '.d', '.lib', '.exp')) { continue }
        if ($f.BaseName -notmatch '^((?:lib)?nikgob(?:_[a-z0-9_]+)?)-([0-9a-f]{16})$') { continue }
        $key = "$($Matches[1])$($f.Extension.ToLowerInvariant())"
        if (-not $groups.ContainsKey($key)) {
            $groups[$key] = [System.Collections.Generic.List[System.IO.FileInfo]]::new()
        }
        $groups[$key].Add($f)
    }

    foreach ($entry in $groups.GetEnumerator()) {
        $items = @($entry.Value | Sort-Object LastWriteTimeUtc -Descending)
        # Keep the 2 newest hashes (active dev + test builds) so default cleanup
        # never evicts a warm dev build after running tests (or vice versa).
        if ($items.Count -le 2) { continue }
        $cutoff = $items[0].LastWriteTimeUtc.AddMinutes(-15)
        foreach ($old in $items[2..($items.Count - 1)]) {
            if ($old.LastWriteTimeUtc -lt $cutoff) {
                Remove-SafePath $old.FullName
            }
        }
    }
}

if ($All) {
    Write-Host "Cleaning all build artifacts under $TargetDir..." -ForegroundColor Cyan
    Get-ChildItem -LiteralPath $TargetDir -Force -ErrorAction SilentlyContinue | ForEach-Object {
        if ($nikgobRunning -and $_.PSIsContainer -and $_.Name -in @('debug', 'release')) {
            Get-ChildItem -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue | ForEach-Object {
                if ($_.Name -in @('nikgob.exe', 'nikgob.pdb')) {
                    Write-Host "  Skipping running executable artifact: $($_.FullName)" -ForegroundColor Yellow
                    $script:skippedLocked++
                } else {
                    Remove-SafePath $_.FullName
                }
            }
        } else {
            Remove-SafePath $_.FullName
        }
    }
} elseif ($IncrementalOnly) {
    Write-Host "Cleaning incremental caches under $TargetDir..." -ForegroundColor Cyan
    Get-ChildItem -LiteralPath $TargetDir -Directory -Force -ErrorAction SilentlyContinue | ForEach-Object {
        $inc = Join-Path $_.FullName 'incremental'
        if (Test-Path -LiteralPath $inc) {
            Remove-SafePath $inc
        }
    }
} else {
    Write-Host "Cleaning incremental caches and stale build artifacts..." -ForegroundColor Cyan
    Get-ChildItem -LiteralPath $TargetDir -Directory -Force -ErrorAction SilentlyContinue | ForEach-Object {
        $inc = Join-Path $_.FullName 'incremental'
        if (Test-Path -LiteralPath $inc) {
            Remove-SafePath $inc
        }
    }

    $nextestDir = Join-Path $TargetDir 'nextest'
    if (Test-Path -LiteralPath $nextestDir) {
        Remove-SafePath $nextestDir
    }

    $depsDir = Join-Path $debugDir 'deps'
    if (Test-Path -LiteralPath $depsDir) {
        # Remove hashed test/build executables, PDBs, and MSVC ILKs in debug/deps.
        # Active desktop builds live at target/debug/nikgob.exe, not in deps/.
        Get-ChildItem -LiteralPath $depsDir -File -ErrorAction SilentlyContinue |
            Where-Object {
                $_.Extension -in @('.exe', '.pdb', '.ilk') -and
                $_.BaseName -match '-[0-9a-f]{16}$'
            } | ForEach-Object {
                Remove-SafePath $_.FullName
            }

        # Prune older superseded hashes of workspace crates while keeping the latest build warm.
        Remove-SupersededWorkspaceDeps $depsDir
    }

    if ($StaleHours -gt 0) {
        $cutoffUtc = (Get-Date).ToUniversalTime().AddHours(-$StaleHours)
        Write-Host ("Pruning hashed artifacts older than {0:N1} hour(s)..." -f $StaleHours) -ForegroundColor Cyan
        Get-ChildItem -LiteralPath $TargetDir -Directory -Force -ErrorAction SilentlyContinue | ForEach-Object {
            $profileDeps = Join-Path $_.FullName 'deps'
            if (Test-Path -LiteralPath $profileDeps) {
                Get-ChildItem -LiteralPath $profileDeps -File -ErrorAction SilentlyContinue |
                    Where-Object {
                        $_.BaseName -match '-[0-9a-f]{16}$' -and
                        $_.LastWriteTimeUtc -lt $cutoffUtc
                    } | ForEach-Object {
                        Remove-SafePath $_.FullName
                    }
            }
            $profileBuild = Join-Path $_.FullName 'build'
            if (Test-Path -LiteralPath $profileBuild) {
                Get-ChildItem -LiteralPath $profileBuild -Directory -ErrorAction SilentlyContinue |
                    Where-Object {
                        $_.Name -match '-[0-9a-f]{16}$' -and
                        $_.LastWriteTimeUtc -lt $cutoffUtc
                    } | ForEach-Object {
                        Remove-SafePath $_.FullName
                    }
            }
        }
    }

    if ($IncludeDist) {
        Write-Host "Cleaning release distribution and cross-compile target directories..." -ForegroundColor Cyan
        foreach ($name in @('dist', 'aarch64-linux-android', 'x86_64-pc-windows-msvc', 'x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu')) {
            $p = Join-Path $TargetDir $name
            if (Test-Path -LiteralPath $p) {
                Remove-SafePath $p
            }
        }
    }
}

if ($DryRun) {
    Write-Host ("Dry run complete: would free {0:N2} GB ({1})." -f ($script:plannedBytes / 1GB), (Format-Size $script:plannedBytes)) -ForegroundColor Green
} else {
    $totalAfter = Get-DirBytes $TargetDir
    $freed = [Math]::Max(0L, $totalBefore - $totalAfter)
    Write-Host ("Cleanup complete: freed {0:N2} GB ({1}). Remaining: {2}." -f ($freed / 1GB), (Format-Size $freed), (Format-Size $totalAfter)) -ForegroundColor Green
}

if ($script:skippedLocked -gt 0) {
    Write-Host "Skipped $($script:skippedLocked) protected/in-use item(s)." -ForegroundColor Yellow
}
