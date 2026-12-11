# FindWiz search measurements

## Reproduce the CLI comparison

Build the release CLI and run the acceptance script with Python 3 and ripgrep on the path. Set `--cli` to the release executable in your Cargo target directory. On Windows the executable is named `findwiz-cli.exe`.

```sh
cargo build --locked --release --no-default-features --bin findwiz-cli
python3 scripts/search-acceptance.py --cli target/release/findwiz-cli --files 100000 --repeats 7
```

Use `--fixture-parent` to select an existing directory on the filesystem you want to measure. The script generates empty files in a temporary directory, keeps its FindWiz state in that directory, and removes the directory after the run. `--check-only` runs the differential correctness checks without requiring ripgrep. Add `--check-background` to verify local filesystem notifications and the single-instance lock.

## What the comparison measures

- The benchmark generates 100,000 ASCII filenames across 500 folders. Each product returns all matching file paths. The script validates every result against the generated filenames outside the timer.
- FindWiz builds a persistent index once. Each timed invocation launches the CLI, opens that index, searches for a literal substring in the basename, serializes the results as JSON and returns them through stdout. The build time and state size are recorded separately.
- Ripgrep enumerates matching files using `rg --files --hidden --no-ignore --null --iglob '*query*'`. The case-insensitive glob matches the basename, and ripgrep writes NUL-delimited paths. It walks the filesystem for every query. The names and queries are ASCII to keep case matching equivalent. Ripgrep reports files and the fixture contains no matching directory names.
- The timer includes launching and waiting for every subprocess and capturing its output. The first pass follows fixture creation and the FindWiz index build. Warm medians use a new set of processes for each of seven repetitions with the two products alternating order. Filesystem caches are left in their operating system state throughout, including during the first pass.

The comparison represents repeated command-line searches on one fixture. Results depend on filesystem, directory shape, cache state, commonness of the search text, process start time and output size. Other persistent filename indexes, desktop keystroke latency, physical cold-cache runs and file-content search are outside its scope.
