# SearchWiz design research

SearchWiz indexes filenames for local search. The useful measures for this workload are initial index time, update latency, and time to the first useful results. Repeated searches, a cold application launch, and a first disk scan measure different work.

| Reference | Design implication for SearchWiz |
| --- | --- |
| [Everything indexes](https://www.voidtools.com/support/everything/indexes/) | Everything can use the NTFS USN Journal on Windows. A portable directory walker and native filesystem notifications provide a common baseline. An NTFS journal backend deserves a separate benchmark on a real volume. |
| [plocate](https://plocate.sesse.net/) | Three-character sequences narrow substring searches using posting lists. Common and one-character queries deserve separate tests from rare filenames. |
| [SQLite FTS5 trigram tokenizer](https://www.sqlite.org/fts5.html#the_trigram_tokenizer) | A persistent SQLite index can serve interactive substring queries across process launches. Short terms require another query path. |
| [notify platform notes](https://docs.rs/notify/latest/notify/) | Native watchers can miss events or encounter OS watch limits, especially on network mounts. Reconciliation is necessary for eventual correctness. |
| [Windows Crawl Scope Manager](https://learn.microsoft.com/en-us/windows/win32/search/-search-3x-wds-extidx-csm) | Windows manages its own search catalog. A desktop app can request folder inclusion. SearchWiz maintains its own index and CLI independently. |

## Index storage

### Where the bytes went

A real FindWiz 0.2 index with 8,748,782 entries used 3,797,303,296 bytes, plus a 2,164,763,392-byte write-ahead log from an unfinished refresh: about 434 bytes per entry before the log. Every entry stored its full path as UTF-16 (238 bytes on average), its case-folded name twice (in the table and in a name index, 24 bytes each), a path hash index and trigram postings. SearchWiz 0.3 stored each parent path once and dropped the trigram positions, which halved the synthetic index.

The names themselves average 24 bytes. Everything else is structure, so the large win is to store structure that costs a few bytes per entry instead of whole paths and postings.

### What the compact tree stores

Each entry keeps its name, a kind byte and the ID of its parent folder. Paths are rebuilt by following parents to a root, which costs a few dictionary lookups per result. Entries are grouped in segments of 4,096 IDs and each segment is stored as one zstd-compressed row with its columns grouped: kinds, parent IDs as zigzag deltas from the entry's own ID, name lengths, then names. Grouping like with like is what makes the row compress well: siblings were scanned together, so parent deltas are small and repetitive, and neighbouring names share prefixes and extensions.

Estimated on the real paths above, the layout is 27.5 bytes per entry before compression and 7.8 after (zlib level 6 as a stand-in for zstd). The implementation measured 7.99 bytes per entry on the same list. See [performance](performance.md).

### Alternatives considered

| Option | Why it was not chosen |
| --- | --- |
| Keep trigram postings | Postings cost more than the names they index. Without positions they still need a verification pass, and one- and two-character queries fall back to scanning anyway. |
| Front coding of sorted names | Saves space when names are sorted, but the tree keeps names in folder order so parents stay close, and zstd already removes most shared prefixes within a segment. |
| FST (finite-state transducer) | Excellent for exact and prefix lookups on an immutable sorted set. Substring and wildcard search need a full traversal, and every live change would rebuild or layer the set. |
| Succinct or wavelet structures | Answer rank and select queries in compressed space but are complex to update in place. The workload here is a full scan of about 200 MB that already finishes in tens of milliseconds. |
| zstd with a trained dictionary | Helps blocks of a few kilobytes. Segments are 50–100 KB before compression, where a dictionary adds little and must be stored and versioned. |
| A custom file instead of SQLite | Would lose crash-safe transactions, concurrent snapshots, WAL readers and the existing relocation and compaction tools. SQLite holds about 2,000 compressed rows per 8 million entries, so its overhead is small. |

### Searching without an index

Readers keep each segment's names case-folded in one NUL-separated buffer. A plain word is found with SIMD substring search over that buffer (the `memchr` crate), and a second pass on `"\0" + word` finds names that start with it, which rank first. Wildcards, `ext:` and `regex:` compile to one regular expression whose `^` and `$` match at the NUL separators, so the regex engine's own literal prefilters do the scanning. Segments are searched in parallel. Everything takes the same approach, scanning names in memory instead of maintaining substring postings.

## Keeping the index current


The per-user background worker starts with a catch-up scan to find changes made while it was off. The last committed index remains available to readers during a refresh. Ordinary local file events are coalesced for about 300 milliseconds. Ambiguous changes can trigger a broader scan. Healthy watches reconcile daily; roots that cannot be watched are retried more often. Starting at sign-in uses the current user's filesystem permissions and does not require a machine-wide indexing service.
