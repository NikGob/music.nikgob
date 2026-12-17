<#
.SYNOPSIS
    Inspects target/ disk usage and safely cleans incremental caches and stale test artifacts.

.DESCRIPTION
    Prints a size breakdown of target/, then removes:
      - Default: incremental caches (target/*/incremental), stale test executables/PDBs
        under target/debug/deps, and target/nextest.
      - -IncrementalOnly: only incremental cache directories under target/.
      - -All: all build artifacts under target/, skipping any files belonging to a
        currently running nikgob.exe process.

    Never kills or stops a running nikgob.exe process.

.PARAMETER IncrementalOnly
    Only remove incremental compilation cache directories.

.PARAMETER All
    Remove all build artifacts under target/ (while preserving a running nikgob.exe).

.PARAMETER DryRun
    Report what would be deleted without removing any files.

.PARAMETER TargetDir
    Path to the Cargo target directory. Defaults to <repo-root>\target.
#>
[CmdletBinding()]
param(
    [switch]$IncrementalOnly,
    [switch]$All,
    [switch]$DryRun,
    [string]$TargetDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($IncrementalOnly -and $All) {
    throw "Cannot specify both -IncrementalOnly and -All."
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
    if (Test-Path -LiteralPath $depsDir) {
        foreach ($f in (Get-ChildItem -LiteralPath $depsDir -Filter '*.exe' -File -ErrorAction SilentlyContinue)) {
            $depsExeBytes += $f.Length
        }
        foreach ($f in (Get-ChildItem -LiteralPath $depsDir -Filter '*.pdb' -File -ErrorAction SilentlyContinue)) {
            $depsPdbBytes += $f.Length
        }
    }
    Write-Host ("    debug/incremental      {0,10}" -f (Format-Size $incBytes))
    Write-Host ("    debug/deps (*.exe)     {0,10}" -f (Format-Size $depsExeBytes))
    Write-Host ("    debug/deps (*.pdb)     {0,10}" -f (Format-Size $depsPdbBytes))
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
    Write-Host "Cleaning incremental caches and stale test artifacts..." -ForegroundColor Cyan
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
