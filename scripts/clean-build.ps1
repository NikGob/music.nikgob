<#
.SYNOPSIS
    Inspects target/ disk usage and safely cleans incremental caches and stale build artifacts.

.DESCRIPTION
    Prints a size breakdown of target/, then removes:
      - Default: incremental caches (target/*/incremental), target/nextest, stale test
        executables/PDBs/ILKs under target/debug/deps, target/debug/examples (unless
        -KeepExamples), superseded crate hashes across ALL crates under target/debug/deps
        (keeping 2 newest per crate version) and target/release/deps (keeping 1 newest per
        crate version), superseded target/{debug,release}/build directories (and crates removed
        from Cargo.lock), and orphaned target/{debug,release}/.fingerprint directories.
      - -IncrementalOnly: only incremental cache directories under target/.
      - -StaleHours <N>: in addition to default cleanup, removes hashed files under
        target/*/deps and target/*/build not modified in the last <N> hours.
      - -IncludeDist: also removes target/dist and cross-compile target directories
        (e.g. target/aarch64-linux-android).
      - -KeepReleases <N>: when > 0, also prunes older versioned artifacts under releases/,
        keeping the <N> newest semantic versions.
      - -All: all build artifacts under target/, skipping any files belonging to a
        currently running nikgob, nikgob-phone, or nikgobd process.

    Never kills or stops a running nikgob, nikgob-phone, or nikgobd process.

.PARAMETER IncrementalOnly
    Only remove incremental compilation cache directories.

.PARAMETER All
    Remove all build artifacts under target/ (while preserving running nikgob binaries).

.PARAMETER IncludeDist
    Also remove release distribution (target/dist) and cross-compile target directories.

.PARAMETER KeepExamples
    Keep target/debug/examples during default cleanup.

.PARAMETER KeepReleases
    Keep the newest N semantic versions in releases/ and prune older ones (0 disables).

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
    [switch]$KeepExamples,
    [int]$KeepReleases = 0,
    [double]$StaleHours = 0,
    [switch]$DryRun,
    [string]$TargetDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if ($IncrementalOnly -and ($All -or $IncludeDist -or $StaleHours -gt 0 -or $KeepReleases -gt 0)) {
    throw "Cannot combine -IncrementalOnly with -All, -IncludeDist, -StaleHours, or -KeepReleases."
}

if ($StaleHours -lt 0) {
    throw "-StaleHours must be non-negative."
}

if ($KeepReleases -lt 0) {
    throw "-KeepReleases must be non-negative."
}

$repoRoot = Split-Path -Parent $PSScriptRoot
if (-not $TargetDir) {
    $TargetDir = Join-Path $repoRoot 'target'
}

if (-not (Test-Path -LiteralPath $TargetDir)) {
    Write-Host "Target directory does not exist: $TargetDir"
    exit 0
}

$TargetDir = (Resolve-Path -LiteralPath $TargetDir).Path
$targetParent = Split-Path -Parent $TargetDir

function Format-Size([long]$Bytes) {
    if ($Bytes -ge 1GB) { return '{0:N2} GB' -f ($Bytes / 1GB) }
    if ($Bytes -ge 1MB) { return '{0:N1} MB' -f ($Bytes / 1MB) }
    if ($Bytes -ge 1KB) { return '{0:N1} KB' -f ($Bytes / 1KB) }
    return "$Bytes B"
}

function Get-DirBytes([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return 0L }
    [long]$total = 0
    $stack = [System.Collections.Generic.Stack[System.IO.DirectoryInfo]]::new()
    try {
        $stack.Push([System.IO.DirectoryInfo]::new($Path))
    } catch {
        return 0L
    }
    while ($stack.Count -gt 0) {
        $dir = $stack.Pop()
        try {
            foreach ($f in $dir.EnumerateFiles()) {
                $total += $f.Length
            }
            foreach ($sub in $dir.EnumerateDirectories()) {
                if (-not ($sub.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
                    $stack.Push($sub)
                }
            }
        } catch {
            # Skip inaccessible directories.
        }
    }
    return $total
}

$script:TrackedProcessNames = @('nikgob', 'nikgob-phone', 'nikgobd')

function Get-RunningNikgobInfo {
    $paths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $procNames = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $artifactNames = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)

    foreach ($procName in $script:TrackedProcessNames) {
        $procs = @(Get-Process -Name $procName -ErrorAction SilentlyContinue)
        if ($procs.Count -eq 0) { continue }
        [void]$procNames.Add($procName)
        [void]$artifactNames.Add("$procName.exe")
        [void]$artifactNames.Add("$procName.pdb")
        foreach ($proc in $procs) {
            try {
                if ($proc.Path) {
                    [void]$paths.Add($proc.Path)
                    $pdb = [System.IO.Path]::ChangeExtension($proc.Path, '.pdb')
                    if ($pdb) { [void]$paths.Add($pdb) }
                }
            } catch {
                # Ignore inaccessible process metadata; ArtifactNames still protects debug/release binaries.
            }
        }
    }

    return [PSCustomObject]@{
        Paths         = $paths
        ProcessNames  = @($procNames | Sort-Object)
        ArtifactNames = $artifactNames
        AnyRunning    = ($procNames.Count -gt 0)
    }
}

function Get-CargoLockInfo([string]$RootDir) {
    $lockPath = Join-Path $RootDir 'Cargo.lock'
    if (-not (Test-Path -LiteralPath $lockPath)) { return $null }

    $exactVersions = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $rawNameCounts = @{}
    $normNameCounts = @{}

    $reader = $null
    try {
        $reader = [System.IO.StreamReader]::new($lockPath)
        $curName = $null
        while ($null -ne ($line = $reader.ReadLine())) {
            if ($line -eq '[[package]]') {
                $curName = $null
            } elseif ($line -match '^name = "([^"]+)"$') {
                $curName = $Matches[1]
            } elseif ($null -ne $curName -and $line -match '^version = "([^"]+)"$') {
                $ver = $Matches[1]
                [void]$exactVersions.Add("$curName-$ver")

                $rawKey = $curName.ToLowerInvariant()
                if ($rawNameCounts.ContainsKey($rawKey)) {
                    $rawNameCounts[$rawKey] = [int]$rawNameCounts[$rawKey] + 1
                } else {
                    $rawNameCounts[$rawKey] = 1
                }

                $normKey = $rawKey.Replace('-', '_')
                if ($normNameCounts.ContainsKey($normKey)) {
                    $normNameCounts[$normKey] = [int]$normNameCounts[$normKey] + 1
                } else {
                    $normNameCounts[$normKey] = 1
                }
                $curName = $null
            }
        }
    } finally {
        if ($null -ne $reader) { $reader.Dispose() }
    }

    if ($exactVersions.Count -eq 0) { return $null }
    return @{
        ExactVersions  = $exactVersions
        RawNameCounts  = $rawNameCounts
        NormNameCounts = $normNameCounts
    }
}

function Get-DepFileRegistryPkg([string]$DepFilePath) {
    if (-not $DepFilePath -or -not (Test-Path -LiteralPath $DepFilePath)) { return $null }
    $reader = $null
    try {
        $reader = [System.IO.StreamReader]::new($DepFilePath)
        $buf = New-Object char[] 4096
        $n = $reader.Read($buf, 0, $buf.Length)
        if ($n -le 0) { return $null }
        $head = -join $buf[0..($n - 1)]
        if ($head -match '[\\/]registry[\\/]src[\\/][^\\/\s]+[\\/]([A-Za-z0-9_.-]+-\d+\.\d+\.\d+[^\\/\s:]*)[\\/]') {
            return $Matches[1]
        }
    } catch {
        return $null
    } finally {
        if ($null -ne $reader) { $reader.Dispose() }
    }
    return $null
}

$runningInfo = Get-RunningNikgobInfo
$runningPaths = $runningInfo.Paths
if ($runningInfo.AnyRunning) {
    $runningList = ($runningInfo.ProcessNames | ForEach-Object { "$_.exe" }) -join ', '
    Write-Host "Note: running process(es) detected ($runningList); their binaries will not be killed or touched." -ForegroundColor Yellow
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
    $buildBytes = Get-DirBytes (Join-Path $debugDir 'build')
    $examplesBytes = Get-DirBytes (Join-Path $debugDir 'examples')
    $fpBytes = Get-DirBytes (Join-Path $debugDir '.fingerprint')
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
    if ($buildBytes -gt 0) {
        Write-Host ("    debug/build            {0,10}" -f (Format-Size $buildBytes))
    }
    if ($examplesBytes -gt 0) {
        Write-Host ("    debug/examples         {0,10}" -f (Format-Size $examplesBytes))
    }
    if ($fpBytes -gt 0) {
        Write-Host ("    debug/.fingerprint     {0,10}" -f (Format-Size $fpBytes))
    }
}

$releaseDir = Join-Path $TargetDir 'release'
if (Test-Path -LiteralPath $releaseDir) {
    $relDepsBytes = Get-DirBytes (Join-Path $releaseDir 'deps')
    $relBuildBytes = Get-DirBytes (Join-Path $releaseDir 'build')
    Write-Host ("    release/deps           {0,10}" -f (Format-Size $relDepsBytes))
    if ($relBuildBytes -gt 0) {
        Write-Host ("    release/build          {0,10}" -f (Format-Size $relBuildBytes))
    }
}

$releasesDir = Join-Path $repoRoot 'releases'
if (Test-Path -LiteralPath $releasesDir) {
    $relArchiveBytes = Get-DirBytes $releasesDir
    if ($relArchiveBytes -gt 0) {
        Write-Host ("  {0,-24} {1,10}  (pass -KeepReleases <N> to prune older versions)" -f 'releases/', (Format-Size $relArchiveBytes))
    }
}
Write-Host ""

$script:plannedBytes = 0L
$script:plannedItems = 0
$script:skippedLocked = 0
$script:plannedRemovedPaths = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)

function Test-PathContainsRunningBinary([string]$DirPath) {
    if ($null -eq $runningPaths -or $runningPaths.Count -eq 0) { return $false }
    $prefix = $DirPath.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    foreach ($rp in $runningPaths) {
        if ($rp.StartsWith($prefix, [System.StringComparison]::OrdinalIgnoreCase)) {
            return $true
        }
    }
    return $false
}

function Remove-SafePath([string]$Path, [switch]$QuietDryRun) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    if ($script:plannedRemovedPaths.Contains($Path)) { return }
    if ($null -ne $runningPaths -and $runningPaths.Contains($Path)) {
        Write-Host "  Skipping running binary: $Path" -ForegroundColor Yellow
        $script:skippedLocked++
        return
    }
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($null -eq $item) { return }

    if ($item.PSIsContainer) {
        if (Test-PathContainsRunningBinary $Path) {
            Get-ChildItem -LiteralPath $Path -Force -ErrorAction SilentlyContinue | ForEach-Object {
                Remove-SafePath $_.FullName -QuietDryRun:$QuietDryRun
            }
            return
        }
        $size = Get-DirBytes $Path
        $script:plannedBytes += $size
        $script:plannedItems++
        [void]$script:plannedRemovedPaths.Add($Path)
        if ($DryRun) {
            if (-not $QuietDryRun) {
                Write-Host ("  [DryRun] Remove dir  {0} ({1})" -f $Path, (Format-Size $size))
            }
            return
        }
        try {
            Remove-Item -LiteralPath $Path -Recurse -Force -ErrorAction Stop
        } catch {
            # Roll back whole-directory accounting before recursing into unlocked children.
            $script:plannedBytes -= $size
            $script:plannedItems--
            [void]$script:plannedRemovedPaths.Remove($Path)
            # Fall back to deleting unlocked children if a running process holds one file.
            Get-ChildItem -LiteralPath $Path -Force -ErrorAction SilentlyContinue | ForEach-Object {
                Remove-SafePath $_.FullName -QuietDryRun:$QuietDryRun
            }
        }
    } else {
        $script:plannedBytes += [long]$item.Length
        $script:plannedItems++
        [void]$script:plannedRemovedPaths.Add($Path)
        if ($DryRun) {
            if (-not $QuietDryRun) {
                Write-Host ("  [DryRun] Remove file {0} ({1})" -f $Path, (Format-Size $item.Length))
            }
            return
        }
        try {
            Remove-Item -LiteralPath $Path -Force -ErrorAction Stop
        } catch {
            $script:plannedBytes -= [long]$item.Length
            $script:plannedItems--
            [void]$script:plannedRemovedPaths.Remove($Path)
            $script:skippedLocked++
        }
    }
}

function Remove-SupersededDeps([string]$DepsDir, [int]$KeepCount, [hashtable]$LockInfo, [datetime]$GraceCutoffUtc) {
    if (-not (Test-Path -LiteralPath $DepsDir)) { return }

    # Group all sibling files sharing the same 16-hex Cargo metadata hash.
    $byHash = @{}
    foreach ($f in (Get-ChildItem -LiteralPath $DepsDir -File -ErrorAction SilentlyContinue)) {
        if ($script:plannedRemovedPaths.Contains($f.FullName)) { continue }
        if ($f.Name -notmatch '^(.+)-([0-9a-f]{16})(\.(?:dll\.lib|dll\.exp|rcgu\.o|rlib|rmeta|d|lib|exp|dll|so|dylib|pdb|exe|ilk|a))$') {
            continue
        }
        $rawStem = $Matches[1]
        $hash = $Matches[2].ToLowerInvariant()
        $suffix = $Matches[3].ToLowerInvariant()

        if (-not $byHash.ContainsKey($hash)) {
            $byHash[$hash] = [PSCustomObject]@{
                Hash           = $hash
                CrateIdent     = $null
                FallbackStem   = $rawStem
                DepFile        = $null
                HasExe         = $false
                HasLib         = $false
                HasMeta        = $false
                NewestWriteUtc = $f.LastWriteTimeUtc
                Files          = [System.Collections.Generic.List[System.IO.FileInfo]]::new()
            }
        }
        $entry = $byHash[$hash]
        $entry.Files.Add($f)
        if ($f.LastWriteTimeUtc -gt $entry.NewestWriteUtc) {
            $entry.NewestWriteUtc = $f.LastWriteTimeUtc
        }
        if ($suffix -eq '.exe') {
            $entry.HasExe = $true
        } elseif ($suffix -in @('.rlib', '.dll', '.so', '.dylib', '.lib', '.dll.lib', '.a')) {
            $entry.HasLib = $true
        } elseif ($suffix -eq '.rmeta') {
            $entry.HasMeta = $true
        }

        if ($suffix -eq '.d') {
            $entry.CrateIdent = $rawStem.ToLowerInvariant()
            $entry.DepFile = $f.FullName
        } elseif ($null -eq $entry.CrateIdent -and $suffix -in @('.rlib', '.rmeta', '.a')) {
            $entry.CrateIdent = ($rawStem -replace '^lib', '').ToLowerInvariant()
        }
    }

    # Group hashes by (crate_ident, exact_registry_version_if_known, artifact_kind) so
    # multiple active semver versions and check-only .rmeta vs compiled .rlib hashes are
    # preserved independently, while orphaned sidecar-only hashes are pruned directly.
    $groups = @{}
    foreach ($entry in $byHash.Values) {
        $artifactKind = if ($entry.HasExe) {
            'bin'
        } elseif ($entry.HasLib) {
            'lib'
        } elseif ($entry.HasMeta) {
            'rmeta'
        } else {
            'orphan'
        }

        if ($artifactKind -eq 'orphan') {
            # Leftover sidecar files (e.g. .d/.pdb/.exp after a test .exe was removed)
            # must not occupy a keep slot or keep stale .fingerprint entries alive.
            if ($entry.NewestWriteUtc -lt $GraceCutoffUtc) {
                foreach ($file in $entry.Files) {
                    Remove-SafePath $file.FullName -QuietDryRun
                }
            }
            continue
        }

        $ident = if ($entry.CrateIdent) { $entry.CrateIdent } else { ($entry.FallbackStem -replace '^lib', '').ToLowerInvariant() }
        $regPkg = Get-DepFileRegistryPkg $entry.DepFile

        if ($regPkg -and $null -ne $LockInfo -and -not $LockInfo.ExactVersions.Contains($regPkg)) {
            # Dead crate/version removed from Cargo.lock (e.g. aws-lc-sys).
            if ($entry.NewestWriteUtc -lt $GraceCutoffUtc) {
                foreach ($file in $entry.Files) {
                    Remove-SafePath $file.FullName -QuietDryRun
                }
            }
            continue
        }

        if ($regPkg) {
            $groupKey = "$ident|$($regPkg.ToLowerInvariant())|$artifactKind"
            $effectiveKeep = $KeepCount
        } else {
            $groupKey = "$ident|$artifactKind"
            $verCount = 1
            if ($null -ne $LockInfo -and $LockInfo.NormNameCounts.ContainsKey($ident)) {
                $verCount = [int]$LockInfo.NormNameCounts[$ident]
            }
            $effectiveKeep = $KeepCount * [Math]::Max(1, $verCount)
        }

        if (-not $groups.ContainsKey($groupKey)) {
            $groups[$groupKey] = [PSCustomObject]@{
                EffectiveKeep = $effectiveKeep
                Entries       = [System.Collections.Generic.List[object]]::new()
            }
        }
        $groups[$groupKey].Entries.Add($entry)
    }

    foreach ($group in $groups.Values) {
        $ordered = @($group.Entries | Sort-Object NewestWriteUtc -Descending)
        if ($ordered.Count -le $group.EffectiveKeep) { continue }
        foreach ($old in $ordered[$group.EffectiveKeep..($ordered.Count - 1)]) {
            if ($old.NewestWriteUtc -lt $GraceCutoffUtc) {
                foreach ($file in $old.Files) {
                    Remove-SafePath $file.FullName -QuietDryRun
                }
            }
        }
    }
}

function Remove-SupersededBuildDirs([string]$BuildDir, [int]$KeepCount, [hashtable]$LockInfo, [datetime]$GraceCutoffUtc) {
    if (-not (Test-Path -LiteralPath $BuildDir)) { return }

    $groups = @{}
    foreach ($d in (Get-ChildItem -LiteralPath $BuildDir -Directory -ErrorAction SilentlyContinue)) {
        if ($script:plannedRemovedPaths.Contains($d.FullName)) { continue }
        if ($d.Name -notmatch '^(.+)-([0-9a-f]{16})$') { continue }
        $crateName = $Matches[1].ToLowerInvariant()

        if ($null -ne $LockInfo -and -not $LockInfo.RawNameCounts.ContainsKey($crateName)) {
            if ($d.LastWriteTimeUtc -lt $GraceCutoffUtc) {
                Remove-SafePath $d.FullName -QuietDryRun
            }
            continue
        }

        $isOut = (Test-Path -LiteralPath (Join-Path $d.FullName 'output')) -or
            (Test-Path -LiteralPath (Join-Path $d.FullName 'out')) -or
            (Test-Path -LiteralPath (Join-Path $d.FullName 'invoked.timestamp'))
        $kind = if ($isOut) { 'out' } else { 'script' }
        $verCount = 1
        if ($null -ne $LockInfo -and $LockInfo.RawNameCounts.ContainsKey($crateName)) {
            $verCount = [int]$LockInfo.RawNameCounts[$crateName]
        }
        $effectiveKeep = $KeepCount * [Math]::Max(1, $verCount)
        $groupKey = "$crateName|$kind"

        if (-not $groups.ContainsKey($groupKey)) {
            $groups[$groupKey] = [PSCustomObject]@{
                EffectiveKeep = $effectiveKeep
                Dirs          = [System.Collections.Generic.List[System.IO.DirectoryInfo]]::new()
            }
        }
        $groups[$groupKey].Dirs.Add($d)
    }

    foreach ($group in $groups.Values) {
        $ordered = @($group.Dirs | Sort-Object LastWriteTimeUtc -Descending)
        if ($ordered.Count -le $group.EffectiveKeep) { continue }
        foreach ($old in $ordered[$group.EffectiveKeep..($ordered.Count - 1)]) {
            if ($old.LastWriteTimeUtc -lt $GraceCutoffUtc) {
                Remove-SafePath $old.FullName -QuietDryRun
            }
        }
    }
}

function Remove-OrphanedFingerprints([string]$ProfileDir, [int]$BinKeepCount, [datetime]$GraceCutoffUtc) {
    $fpDir = Join-Path $ProfileDir '.fingerprint'
    if (-not (Test-Path -LiteralPath $fpDir)) { return }

    $liveHashes = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    foreach ($sub in @('deps', 'build', 'examples')) {
        $subPath = Join-Path $ProfileDir $sub
        if (-not (Test-Path -LiteralPath $subPath)) { continue }
        if ($script:plannedRemovedPaths.Contains($subPath)) { continue }
        foreach ($item in (Get-ChildItem -LiteralPath $subPath -ErrorAction SilentlyContinue)) {
            if ($script:plannedRemovedPaths.Contains($item.FullName)) { continue }
            if ($item.Name -match '-([0-9a-f]{16})(?:\.|$)') {
                [void]$liveHashes.Add($Matches[1])
            }
        }
    }

    $binGroups = @{}
    foreach ($d in (Get-ChildItem -LiteralPath $fpDir -Directory -ErrorAction SilentlyContinue)) {
        if ($d.Name -notmatch '^(.+)-([0-9a-f]{16})$') { continue }
        $crateName = $Matches[1].ToLowerInvariant()
        $hash = $Matches[2]
        if ($liveHashes.Contains($hash)) { continue }

        $hasBinMarker = @(Get-ChildItem -LiteralPath $d.FullName -Filter 'bin-*.json' -File -ErrorAction SilentlyContinue).Count -gt 0
        if ($hasBinMarker) {
            if (-not $binGroups.ContainsKey($crateName)) {
                $binGroups[$crateName] = [System.Collections.Generic.List[System.IO.DirectoryInfo]]::new()
            }
            $binGroups[$crateName].Add($d)
            continue
        }

        if ($d.LastWriteTimeUtc -lt $GraceCutoffUtc) {
            Remove-SafePath $d.FullName -QuietDryRun
        }
    }

    foreach ($list in $binGroups.Values) {
        $ordered = @($list | Sort-Object LastWriteTimeUtc -Descending)
        if ($ordered.Count -le $BinKeepCount) { continue }
        foreach ($old in $ordered[$BinKeepCount..($ordered.Count - 1)]) {
            if ($old.LastWriteTimeUtc -lt $GraceCutoffUtc) {
                Remove-SafePath $old.FullName -QuietDryRun
            }
        }
    }
}

function Remove-OldReleases([string]$ReleasesPath, [int]$KeepCount) {
    if ($KeepCount -le 0 -or -not (Test-Path -LiteralPath $ReleasesPath)) { return }

    $byVersion = @{}
    foreach ($f in (Get-ChildItem -LiteralPath $ReleasesPath -File -ErrorAction SilentlyContinue)) {
        if ($f.Name -notmatch '(?:^|[-_.])(\d+)\.(\d+)\.(\d+)(?=[-_. ]|$)') { continue }
        $verKey = "$($Matches[1]).$($Matches[2]).$($Matches[3])"
        if (-not $byVersion.ContainsKey($verKey)) {
            $byVersion[$verKey] = [PSCustomObject]@{
                Version = [Version]$verKey
                Key     = $verKey
                Files   = [System.Collections.Generic.List[System.IO.FileInfo]]::new()
            }
        }
        $byVersion[$verKey].Files.Add($f)
    }

    $ordered = @($byVersion.Values | Sort-Object Version -Descending)
    if ($ordered.Count -le $KeepCount) {
        Write-Host "releases/: keeping all $($ordered.Count) version(s) (threshold: $KeepCount)." -ForegroundColor Cyan
        return
    }

    $kept = ($ordered[0..($KeepCount - 1)] | ForEach-Object { $_.Key }) -join ', '
    $pruned = ($ordered[$KeepCount..($ordered.Count - 1)] | ForEach-Object { $_.Key }) -join ', '
    Write-Host "Pruning older releases/ versions ($pruned); keeping $kept..." -ForegroundColor Cyan
    foreach ($oldVer in $ordered[$KeepCount..($ordered.Count - 1)]) {
        foreach ($file in $oldVer.Files) {
            Remove-SafePath $file.FullName
        }
    }
}

$lockInfo = Get-CargoLockInfo $targetParent
$graceCutoffUtc = (Get-Date).ToUniversalTime().AddMinutes(-2)

if ($All) {
    Write-Host "Cleaning all build artifacts under $TargetDir..." -ForegroundColor Cyan
    Get-ChildItem -LiteralPath $TargetDir -Force -ErrorAction SilentlyContinue | ForEach-Object {
        if ($runningInfo.AnyRunning -and $_.PSIsContainer -and $_.Name -in @('debug', 'release')) {
            Get-ChildItem -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue | ForEach-Object {
                if ($runningPaths.Contains($_.FullName) -or $runningInfo.ArtifactNames.Contains($_.Name)) {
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

    if (-not $KeepExamples) {
        $examplesDir = Join-Path $debugDir 'examples'
        if (Test-Path -LiteralPath $examplesDir) {
            Remove-SafePath $examplesDir
        }
    }

    $debugDepsDir = Join-Path $debugDir 'deps'
    if (Test-Path -LiteralPath $debugDepsDir) {
        # Remove hashed test/build executables, PDBs, and MSVC ILKs in debug/deps,
        # along with sibling .d/.lib/.exp files belonging to deleted executables so
        # orphaned test metadata cannot occupy keep slots or keep stale fingerprints alive.
        # Active desktop builds live at target/debug/nikgob.exe, not in deps/.
        $debugDepsFiles = @(Get-ChildItem -LiteralPath $debugDepsDir -File -ErrorAction SilentlyContinue)
        $libOrMetaHashes = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        foreach ($f in $debugDepsFiles) {
            if ($f.Name -match '^.+-([0-9a-f]{16})\.(?:rlib|rmeta|dll|so|dylib|a)$') {
                [void]$libOrMetaHashes.Add($Matches[1])
            }
        }

        $removedExeHashes = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
        foreach ($f in $debugDepsFiles) {
            if ($f.Extension -eq '.exe' -and $f.BaseName -match '-([0-9a-f]{16})$') {
                $hash = $Matches[1]
                Remove-SafePath $f.FullName -QuietDryRun
                if ($script:plannedRemovedPaths.Contains($f.FullName)) {
                    [void]$removedExeHashes.Add($hash)
                }
            } elseif ($f.Extension -in @('.pdb', '.ilk') -and $f.BaseName -match '-[0-9a-f]{16}$') {
                Remove-SafePath $f.FullName -QuietDryRun
            }
        }

        if ($removedExeHashes.Count -gt 0) {
            foreach ($f in $debugDepsFiles) {
                if ($script:plannedRemovedPaths.Contains($f.FullName)) { continue }
                if ($f.Name -match '^.+-([0-9a-f]{16})\.(?:d|lib|exp|pdb|ilk)$') {
                    $hash = $Matches[1]
                    if ($removedExeHashes.Contains($hash) -and -not $libOrMetaHashes.Contains($hash)) {
                        Remove-SafePath $f.FullName -QuietDryRun
                    }
                }
            }
        }

        # Prune older superseded hashes across all crates while keeping dev + test builds warm.
        Remove-SupersededDeps -DepsDir $debugDepsDir -KeepCount 2 -LockInfo $lockInfo -GraceCutoffUtc $graceCutoffUtc
    }

    $debugBuildDir = Join-Path $debugDir 'build'
    if (Test-Path -LiteralPath $debugBuildDir) {
        Remove-SupersededBuildDirs -BuildDir $debugBuildDir -KeepCount 2 -LockInfo $lockInfo -GraceCutoffUtc $graceCutoffUtc
    }

    $releaseDepsDir = Join-Path $releaseDir 'deps'
    if (Test-Path -LiteralPath $releaseDepsDir) {
        Remove-SupersededDeps -DepsDir $releaseDepsDir -KeepCount 1 -LockInfo $lockInfo -GraceCutoffUtc $graceCutoffUtc
    }

    $releaseBuildDir = Join-Path $releaseDir 'build'
    if (Test-Path -LiteralPath $releaseBuildDir) {
        Remove-SupersededBuildDirs -BuildDir $releaseBuildDir -KeepCount 1 -LockInfo $lockInfo -GraceCutoffUtc $graceCutoffUtc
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
                        Remove-SafePath $_.FullName -QuietDryRun
                    }
            }
            $profileBuild = Join-Path $_.FullName 'build'
            if (Test-Path -LiteralPath $profileBuild) {
                Get-ChildItem -LiteralPath $profileBuild -Directory -ErrorAction SilentlyContinue |
                    Where-Object {
                        $_.Name -match '-[0-9a-f]{16}$' -and
                        $_.LastWriteTimeUtc -lt $cutoffUtc
                    } | ForEach-Object {
                        Remove-SafePath $_.FullName -QuietDryRun
                    }
            }
        }
    }

    if (Test-Path -LiteralPath $debugDir) {
        Remove-OrphanedFingerprints -ProfileDir $debugDir -BinKeepCount 2 -GraceCutoffUtc $graceCutoffUtc
    }
    if (Test-Path -LiteralPath $releaseDir) {
        Remove-OrphanedFingerprints -ProfileDir $releaseDir -BinKeepCount 1 -GraceCutoffUtc $graceCutoffUtc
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

if ($KeepReleases -gt 0) {
    Remove-OldReleases -ReleasesPath $releasesDir -KeepCount $KeepReleases
}

if ($DryRun) {
    Write-Host ("Dry run complete: would remove {0} item(s) and free {1}." -f $script:plannedItems, (Format-Size $script:plannedBytes)) -ForegroundColor Green
} else {
    $totalAfter = Get-DirBytes $TargetDir
    $freed = [Math]::Max(0L, $totalBefore - $totalAfter)
    Write-Host ("Cleanup complete: freed {0} in target/. Remaining: {1}." -f (Format-Size $freed), (Format-Size $totalAfter)) -ForegroundColor Green
    if ($KeepReleases -gt 0 -and (Test-Path -LiteralPath $releasesDir)) {
        Write-Host ("releases/ remaining: {0}." -f (Format-Size (Get-DirBytes $releasesDir))) -ForegroundColor Green
    }
}

if ($script:skippedLocked -gt 0) {
    Write-Host "Skipped $($script:skippedLocked) protected/in-use item(s)." -ForegroundColor Yellow
}
