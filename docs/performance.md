# FindWiz search measurements

## Windows CLI results

FindWiz 0.1.0 and ripgrep 15.2.0 ran on Windows 11 Pro build 26200 with a Ryzen 5 3600, 32 GiB of RAM and an NVMe NTFS volume. Each search starts a fresh process. Times are wall-clock milliseconds.

In the lighter-load run, FindWiz indexed 100,000 empty files and 500 folders in 1.32 seconds and used 45.0 MiB of local state. This run preceded the final database-path and state-directory fixes.

| Workload | Matches | FindWiz first pass | Ripgrep first pass | FindWiz warm median | Ripgrep warm median |
| --- | ---: | ---: | ---: | ---: | ---: |
| Absent substring | 0 | 16.2 | 77.2 | 14.9 | 77.7 |
| Unique substring | 1 | 15.2 | 73.3 | 15.5 | 74.5 |
| Sparse substring | 100 | 17.2 | 70.8 | 16.9 | 73.6 |
| Common substring | 1,000 | 24.8 | 75.1 | 23.4 | 75.3 |
| Two-character substring | 1 | 40.1 | 72.5 | 41.2 | 75.3 |

The final-source run had multiple background builds competing for host resources. Fixture creation took 92.9 seconds, compared with 24.0 seconds in the lighter-load run. FindWiz took 6.59 seconds to index the fixture and used 45.0 MiB of local state.

| Workload | Matches | FindWiz first pass | Ripgrep first pass | FindWiz warm median | Ripgrep warm median |
| --- | ---: | ---: | ---: | ---: | ---: |
| Absent substring | 0 | 345.4 | 813.1 | 103.6 | 262.3 |
| Unique substring | 1 | 257.7 | 247.6 | 112.1 | 244.0 |
| Sparse substring | 100 | 122.4 | 230.1 | 86.9 | 362.8 |
| Common substring | 1,000 | 109.0 | 445.6 | 104.6 | 389.0 |
| Two-character substring | 1 | 243.8 | 457.4 | 182.1 | 297.2 |

The separate watcher check found a creation, rename and deletion after 367 ms in the lighter-load Windows run, 533 ms on the final Windows source under load, and 312 ms on Ubuntu 24.04 under WSL. The Linux fixture ran on tmpfs. The check uses a small fixture and polls the CLI for the completed update.

## Reproduce the CLI comparison

Build the release CLI and run the acceptance script with Python 3 and ripgrep on the path. Set `--cli` to the release executable in your Cargo target directory. On Windows the executable is named `findwiz-cli.exe`.

```sh
cargo build --locked --release --no-default-features --bin findwiz-cli
python3 scripts/search-acceptance.py --cli target/release/findwiz-cli --files 100000 --repeats 7
```

Use `--fixture-parent` to select an existing directory on the filesystem you want to measure. The script generates empty files in a temporary directory, keeps its FindWiz state in that directory, and removes the directory after the run. `--check-only` runs the differential correctness checks without requiring ripgrep. Add `--check-background` to verify local filesystem notifications and the single-instance lock.

## What the comparison measures

- The benchmark generates 100,000 ASCII filenames across 500 folders. Each product returns all matching file paths. The script validates every result against the generated filenames outside the timer.
- FindWiz builds a persistent index once. Each timed invocation launches the CLI, opens that index, searches for a literal substring in the basename, serializes the results as JSON and returns them through stdout. Its limit is one above the expected match count so the search has to exhaust the query or reveal an extra result. The build time and state size are recorded separately.
- Ripgrep enumerates matching files using `rg --files --hidden --no-ignore --null --iglob '*query*'`. The case-insensitive glob matches the basename, and ripgrep writes NUL-delimited paths. It walks the filesystem for every query. The names and queries are ASCII to keep case matching equivalent. Ripgrep reports files and the fixture contains no matching directory names.
- The timer includes launching and waiting for every subprocess and capturing its output. The first pass follows fixture creation and the FindWiz index build. Warm medians use a new set of processes for each of seven repetitions with the two products alternating order. The operating system manages its filesystem caches throughout the run, including during the first pass.

The comparison represents repeated command-line searches on one fixture. Results depend on filesystem, directory shape, cache state, commonness of the search text, process start time and output size. Other persistent filename indexes, desktop keystroke latency, physical cold-cache runs and file-content search are outside its scope.

## Search engine with one million indexed entries

The release Rust benchmark on the same Windows host creates 1,000,001 synthetic rows through the production SQLite writer. Building and checkpointing took 25.78 seconds. The 538.3 MiB database reopened in 1.53 ms with the filesystem cache warm. This fixture generates database rows directly and times queries through the same engine as the app and CLI. Each query limits results to 80 and runs 15 times on an open database connection.

| Operation | Median | Maximum |
| --- | ---: | ---: |
| Selective Unicode substring, one match | 0.468 ms | 2.81 ms |
| Broad prefix, 80 results | 0.094 ms | 0.216 ms |
| Broad substring, 80 results | 0.325 ms | 0.805 ms |
| Absent single-character query | 367 ms | 401 ms |
| Atomic update for one actual file rename | 1.31 ms | 2.36 ms |

FindWiz uses a trigram index for substring searches with at least three case-folded characters. One- and two-character substrings can require scanning names after the engine looks for exact and prefix results. The absent single-character query measures that scan across this fixture.

```sh
FINDWIZ_BENCH_ENTRIES=1000000 FINDWIZ_BENCH_DIR=/path/to/scratch \
  cargo test --release --lib --no-default-features --locked \
  benchmark_persistent_search_and_file_deltas -- --ignored --nocapture
```
