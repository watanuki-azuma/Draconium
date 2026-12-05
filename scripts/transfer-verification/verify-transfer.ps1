# SPDX-License-Identifier: MPL-2.0
#requires -Version 5.1
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$DraconiumRoot,
    [Parameter(Mandatory)][string]$ScratchDirectory,
    [ValidateRange(1,20)][int]$Trials = 3
)
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'This script measures Windows working set.' }
$sourceModule = Join-Path (Resolve-Path -LiteralPath $DraconiumRoot) 'crates/draconium-host/src/transfer.rs'
$scratch = (Resolve-Path -LiteralPath $ScratchDirectory).Path
$volume = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($scratch))
if ($volume.DriveType -ne 'Fixed' -or $volume.DriveFormat -ne 'NTFS' -or $volume.AvailableFreeSpace -lt 3GB) {
    throw 'Use a local fixed NTFS volume with at least 3 GiB free.'
}
$work = Join-Path $scratch ("draconium-transfer-check-" + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $work
try {
    Copy-Item -LiteralPath $sourceModule -Destination (Join-Path $work 'transfer.rs')
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'worker.rs') -Destination $work
    $exe = Join-Path $work 'transfer-worker.exe'
    & rustc --edition=2024 -O (Join-Path $work 'worker.rs') -o $exe
    if ($LASTEXITCODE -ne 0) { throw "rustc failed: $LASTEXITCODE" }
    function Invoke-Worker([string]$Mode, [string]$Source, [string]$Destination, [int]$Chunks = 0) {
        $arguments = @($Mode, $Source, $Destination)
        if ($Chunks -gt 0) { $arguments += "$Chunks" }
        $json = & $exe @arguments
        if ($LASTEXITCODE -ne 0) { throw "Transfer worker $Mode failed: $LASTEXITCODE" }
        return $json | ConvertFrom-Json
    }
    function Assert-NoStage {
        if (Get-ChildItem -LiteralPath $work -Force -Filter '.draconium-transfer-*.part') {
            throw 'A transfer staging file was left behind.'
        }
    }
    $rows = @()
    $destination = Join-Path $work 'destination.bin'
    foreach ($sizeMiB in @(256, 1024)) {
        $source = Join-Path $work "source-$sizeMiB.bin"
        $random = [Random]::new(123456)
        $block = New-Object byte[] (1MB)
        $stream = [IO.File]::Open($source, 'CreateNew', 'Write', 'None')
        try {
            for ($i=0; $i -lt $sizeMiB; ++$i) {
                $random.NextBytes($block)
                $stream.Write($block, 0, $block.Length)
            }
            $stream.Flush($true)
        } finally { $stream.Dispose() }
        $hash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
        if ($sizeMiB -eq 1024) {
            $null = Invoke-Worker cancel $source $destination 2048
            if (Test-Path -LiteralPath $destination) { throw 'Cancelled copy published a destination.' }
            Assert-NoStage
        }
        for ($trial=1; $trial -le $Trials; ++$trial) {
            $measure = Invoke-Worker copy $source $destination
            if ((Get-Item -LiteralPath $destination).Length -ne ([long]$sizeMiB * 1MB) -or
                (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -ne $hash) {
                throw "Destination checksum or length mismatch for $sizeMiB MiB."
            }
            Assert-NoStage
            if ($sizeMiB -eq 1024 -and $trial -eq 1) {
                # A different source proves that the preexisting output was preserved.
                $other = Join-Path $work 'collision-source.txt'
                Set-Content -LiteralPath $other -Value 'must not overwrite'
                $null = Invoke-Worker collision $other $destination
                if ((Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash -ne $hash) {
                    throw 'Destination changed on name collision.'
                }
                Assert-NoStage
            }
            $rows += [pscustomobject]@{
                SizeMiB=$sizeMiB; Trial=$trial; Seconds=$measure.seconds;
                MiBPerSecond=[Math]::Round($sizeMiB / $measure.seconds, 2);
                PeakWorkingSetMiB=[Math]::Round($measure.peak_working_set_bytes / 1MB, 2);
                PeakWorkingSetBytes=$measure.peak_working_set_bytes; SHA256=$hash
            }
            Remove-Item -LiteralPath $destination
        }
        Remove-Item -LiteralPath $source
    }
    $rows | Format-Table -Property SizeMiB,Trial,Seconds,MiBPerSecond,PeakWorkingSetMiB | Out-Host
    $smallPeak = ($rows | Where-Object SizeMiB -eq 256 | Measure-Object PeakWorkingSetBytes -Maximum).Maximum
    $largePeak = ($rows | Where-Object SizeMiB -eq 1024 | Measure-Object PeakWorkingSetBytes -Maximum).Maximum
    if ($smallPeak -le 0 -or $largePeak -le 0) { throw 'Missing peak working-set measurement.' }
    if ($largePeak -ge 64MB -or ($largePeak - $smallPeak) -ge 16MB) {
        throw 'Working-set guard exceeded; investigate before release.'
    }
    $rows
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
