# Draconium Windows transfer release check

From Windows PowerShell with stable Rust on PATH, a Draconium checkout, and an existing local NTFS directory with at least 3 GiB free:

```powershell
.\scripts\transfer-verification\verify-transfer.ps1 -DraconiumRoot C:\src\Draconium -ScratchDirectory D:\scratch -Trials 3 |
  Export-Csv .\transfer-results.csv -NoTypeInformation
```

Record the tested `git rev-parse HEAD`, Windows version, storage model, and any compression/encryption/antivirus. Use the same volume and settings for comparisons. This is a warm-cache test (fixtures and hashes are created immediately before copying); report individual results and median throughput rather than treating it as cold-disk speed.

The Rust worker compiles the exact production `transfer.rs` without Cargo or extra crates. A separate process generates and hashes physically written seeded fixtures. Each copy gets a fresh worker process; elapsed time includes transfer, flush and publication, while hashing is outside it. Windows reports peak process working set (not machine-wide cache). The provisional guard is a 1 GiB peak under 64 MiB and a peak increase under 16 MiB vs. 256 MiB. Compare actual results, not just pass/fail.

This checks SHA-256, exact size, name collision with a distinct source, and authorization revocation after 2048 64 KiB chunks (~128 MiB), with no final or staged artifact on cancellation. It does not validate renderer responsiveness, navigation, window closure, or multi-DPI behavior. Run those separately using a host-integrated picker screen, with GUI activity during a 1 GiB copy and cleanup checked after cancellation.
