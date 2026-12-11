# File finder design research

FindWiz indexes filenames for local search. The useful measures for this workload are initial index time, update latency, and time to the first useful results. Repeated searches, a cold application launch, and a first disk scan measure different work.

| Reference | Design implication for FindWiz |
| --- | --- |
| [Everything indexes](https://www.voidtools.com/support/everything/indexes/) | Everything can use the NTFS USN Journal on Windows. A portable directory walker and native filesystem notifications provide a common baseline. An NTFS journal backend deserves a separate benchmark on a real volume. |
| [plocate](https://plocate.sesse.net/) | Three-character sequences narrow substring searches using posting lists. Common and one-character queries deserve separate tests from rare filenames. |
| [SQLite FTS5 trigram tokenizer](https://www.sqlite.org/fts5.html#the_trigram_tokenizer) | A persistent SQLite index can serve interactive substring queries across process launches. Short terms require another query path. |
| [notify platform notes](https://docs.rs/notify/latest/notify/) | Native watchers can miss events or encounter OS watch limits, especially on network mounts. Reconciliation is necessary for eventual correctness. |
| [Windows Crawl Scope Manager](https://learn.microsoft.com/en-us/windows/win32/search/-search-3x-wds-extidx-csm) | Windows manages its own search catalog. A desktop app can request folder inclusion. FindWiz maintains its own index and CLI independently. |
