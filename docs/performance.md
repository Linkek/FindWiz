# SearchWiz index performance

SearchWiz stores the index as a tree of names: each entry keeps its name, its kind and its parent folder's ID, in zstd-compressed segments of 4,096 entries inside SQLite. Searches scan an in-memory, case-folded copy of the names on several cores and rebuild paths only for results. SQLite still provides live commits, snapshot reads and atomic filesystem updates. The [design research](design-research.md#index-storage) explains the layout and the alternatives.

All numbers below come from Windows 11 with a Ryzen 5 3600, 32 GiB of RAM and NVMe storage. Searches are medians of repeated warm runs with a limit of 80 results. Nobody flushed the operating system cache or controlled other host load.

## Real index

A real FindWiz 0.2.2 index with **8,748,782 entries** across five drives, one of them a network share, was converted in place from a backup copy. No folder was rescanned.

| Format | Database on disk | Conversion from version 2 |
| --- | ---: | ---: |
| FindWiz 0.2 (version 2) | 3,797,303,296 bytes, plus a 2,164,763,392-byte journal from an unfinished refresh | — |
| SearchWiz 0.3.1 (version 3) | 2,220,576,768 bytes | 292.9 s |
| **Compact tree (version 4)** | **69,943,296 bytes (8.0 bytes per entry)** | **22.3 s** |

Converting the SearchWiz 0.3.1 copy to version 4 took 17.2 s and produced the same 69,943,296 bytes. The version 4 database is 54 times smaller than version 2 and 32 times smaller than version 3.

Searches on the same entries, rebuilt from an exported path list without touching the drives:

| Query | Results | Median |
| --- | ---: | ---: |
| `readme` | 80 | 13.8 ms |
| `e` | 80 | 20.2 ms |
| `zz` | 80 | 7.1 ms |
| `*.pdf` | 80 | 53.7 ms |
| `ext:jpg;png` | 80 | 11.8 ms |
| `regex:^img_\d+\.jpe?g$` | 80 | 7.2 ms |
| `karta*.jpg` | 0 | 7.1 ms |
| `report 2024` | 0 | 7.2 ms |
| `qqqqxyz` | 0 | 6.6 ms |
| `node_modules\lodash` (path term) | 80 | 196.5 ms |

A new reader loaded the tree and answered its first search in 250 ms. The loaded segments use 365,527,932 bytes of memory, 41.8 bytes per entry. Within one process the desktop app's search and its background indexer share that copy. For comparison, Everything's developers quote about 100 MB per million files.

## Paired synthetic benchmark

The layout benchmark below ran with the same fixture and the same build settings against FindWiz 0.2.2, SearchWiz 0.3.1 and the compact tree: 1,000,000 generated names plus their 104,351 folders across three roots, with Unicode names and a synthetic UNC root. Every engine's ordered results are checked against the fixture.

| Measurement | FindWiz 0.2.2 | SearchWiz 0.3.1 | Compact tree |
| --- | ---: | ---: | ---: |
| Database | 633,233,408 B | 346,324,992 B | **5,545,984 B** |
| Build and persist | 96.45 s | 13.21 s | **1.17 s** |
| Reopen and first search | 2.3 ms | 1.3 ms | 91.0 ms |
| One Unicode substring hit | 0.72 ms | 0.26 ms | 1.48 ms |
| Sparse substring, 80 results | 0.85 ms | 0.29 ms | 1.90 ms |
| Broad prefix, 80 results | 0.10 ms | 0.12 ms | 4.67 ms |
| Broad substring, 80 results | 0.56 ms | 0.24 ms | 1.61 ms |
| Absent substring, 3+ characters | 0.22 ms | 0.34 ms | 1.40 ms |
| Absent one-character query | 325.1 ms | 319.0 ms | **1.40 ms** |
| Common one-character query, 80 results | 23.0 ms | 22.9 ms | **1.58 ms** |
| Atomic two-path rename | 3.1 ms | 3.0 ms | 5.7 ms |

Trigram postings answer selective queries in a fraction of a millisecond. The tree takes 1–5 ms for them because it scans every name, but it removes the worst cases: one- and two-character queries no longer fall back to a scan of SQLite pages. A second benchmark puts 1,000,000 files directly in one folder. There a rename takes 21.5 ms, because the writer looks up the name among a million siblings, and a prefix shared by every name takes 18.3 ms.

The compact tree loads names into memory on the first search after opening. The desktop app and the background indexer keep the tree loaded, so this cost is paid once per process.

## SearchWiz 0.3 study

On Windows 11 with a Ryzen 5 3600, an NVMe NTFS volume and 500,001 synthetic entries, the SearchWiz database used **131.0 MiB**, down from **248.6 MiB** in FindWiz 0.2.2, a 47.3% reduction. Building and checkpointing took **12.53 seconds**, down from **118.67 seconds** in that paired run. Build time is sensitive to caches, concurrent workloads and path layout.

A second run with 150,001 entries and reversed build order reduced database size from 74.6 to 39.5 MiB and build time from 24.30 to 3.08 seconds. Short-query and live-rename timings varied across runs.

A separate end-to-end CLI check crawled 12,000 empty files in 120 nested folders with Unicode names. Across three builds per version, FindWiz took a median of 1.317 seconds and wrote a 5,619,712-byte index. SearchWiz took a median of 0.333 seconds and wrote a 2,277,376-byte index. Both returned the same ordered search results and reported 12,254 indexed entries including directories.

| Workload | FindWiz 0.2.2 | SearchWiz 0.3.0 | Static packed file |
| --- | ---: | ---: | ---: |
| Size (MiB) | 248.6 | 131.0 | 45.9 |
| Build and persist (s) | 118.670 | 12.527 | 0.775 |
| Warm reopen (ms) | 2.015 | 1.898 | 1,071.857 |
| One Unicode substring hit (ms) | 0.972 | 0.471 | 63.157 |
| Sparse substring, 80 results (ms) | 1.381 | 1.013 | 1.804 |
| Broad prefix, 80 results (ms) | 0.162 | 0.206 | 0.104 |
| Broad substring, 80 results (ms) | 0.627 | 0.436 | 0.179 |
| Absent substring, 3+ characters (ms) | 0.329 | 0.415 | 65.151 |
| Absent one-character query (ms) | 165.441 | 249.100 | 99.784 |
| Common one-character query, 80 results (ms) | 3.754 | 6.058 | 2.329 |
| Atomic two-path rename (ms) | 3.272 | 7.263 | — |

The fixture uses three roots, shallow and deep paths, Unicode names and a synthetic Windows UNC prefix. It creates rows through each release's normal entry writer. The build includes writes and checkpointing. It excludes path generation and filesystem enumeration. Search measurements are medians of 15 warm trials on open connections, with ordered results checked against the generated filenames. SQLite reopen is the median of 15 openings. The packed file was reopened once per run and parsed into memory. Neither run flushed the operating system cache or controlled other host load. The UNC fixture tests stored path representation. It makes no network requests.

The packed-file prototype uses a parent dictionary, variable-length integers and a contiguous table of names. It is smaller and quicker to write. Selective and missing substrings require scanning names, and reopening rebuilds the in-memory lookup order. The prototype covers immutable snapshots. Crash recovery, concurrent snapshots and live writes would require additional design. SQLite answered selective queries much faster and provides those production behaviors. One- and two-character substring searches can still scan the name index.

## Existing index folders

Indexes from FindWiz 0.1–0.2 (database versions 1 and 2) and SearchWiz 0.3 (version 3) are converted in place the first time a writer opens them, usually the background indexer at startup. The conversion reads every stored path, rebuilds the tree in one SQLite transaction and drops the old tables and trigram index. No folder is rescanned. If the transaction fails or is interrupted, the previous format stays in place and the next start tries again.

`srw search` converts the index itself when no other process is writing it. While another process converts it, search reports that the index is being converted, and `srw status` keeps reporting the old index's counts. Converting the real index described above took 22.3 seconds from version 2 and 17.2 seconds from version 3.

After converting, SearchWiz reclaims the freed pages when SQLite can checkpoint the journal and the index and temporary volumes have enough free space. If reclamation was deferred, `srw storage compact` reclaims pages at the same location. Storage relocation writes a compact copy before switching the profile to the new location.

## Reproduce the comparison

Run the layout benchmark from the SearchWiz repository. It creates and removes its own temporary directory. Set `SEARCHWIZ_BENCH_DIR` to use an existing scratch directory on a specific volume. Keep the same scratch volume and entry count for every build.

```powershell
$env:SEARCHWIZ_BENCH_ENTRIES = '1000000'
cargo test --locked --release --no-default-features --lib benchmark_index_layouts -- --ignored --nocapture
```

To measure an older release with the same fixture, copy the benchmark into its source tree and select the row writer with a configuration flag. FindWiz 0.2.2 also needs the module declaration; SearchWiz 0.3 already has it.

```powershell
$baseline = Join-Path ([System.IO.Path]::GetTempPath()) "searchwiz-baseline-$([guid]::NewGuid())"
git worktree add --detach $baseline v0.3.1
Copy-Item src/index/benchmark.rs "$baseline/src/index/benchmark.rs"
Copy-Item src/index/benchmark "$baseline/src/index" -Recurse -Force
$env:RUSTFLAGS = '--cfg searchwiz_row_index'
cargo test --manifest-path "$baseline/Cargo.toml" --locked --release --no-default-features --lib benchmark_index_layouts -- --ignored --nocapture
Remove-Item Env:RUSTFLAGS
```

Two more ignored tests take your own data and never publish it. `benchmark_exported_path_list` rebuilds a tree from a file of `kind<TAB>path` lines named by `SEARCHWIZ_BENCH_PATHS`. `benchmark_legacy_upgrade` converts the database named by `SEARCHWIZ_BENCH_UPGRADE` in place, so point it at a copy.

The current CLI can also be compared with ripgrep on generated files. Use `--check-only --check-background` to check correctness and live notifications without ripgrep. On Windows, pass the `.exe` path.

```sh
cargo build --locked --release --no-default-features --bin searchwiz-cli
python3 scripts/search-acceptance.py --cli target/release/searchwiz-cli --files 100000 --repeats 7
```
