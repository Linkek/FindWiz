# Search syntax

Type words to find files and folders whose names contain them. Matching ignores case and treats composed and decomposed accents alike (`café` finds `Café`), but it does not strip accents (`cafe` does not find `café`).

| You type | Finds |
| --- | --- |
| `report 2024` | names that contain both `report` and `2024`, in any order |
| `"annual report"` | names that contain the phrase with its space |
| `*.pdf` | names ending in `.pdf` |
| `karta*.jpg` or `"karta*.jpg"` | names that start with `karta` and end in `.jpg` |
| `IMG_????.jpg` | `IMG_` followed by exactly four characters, then `.jpg` |
| `jpg\|png` | names that contain `jpg` or `png` |
| `photo !*.tmp` | names with `photo` that are not `.tmp` files |
| `ext:jpg;png;heic` | names with one of these extensions |
| `projects\karta` or `projects/karta` | full paths that contain `projects\karta` |
| `path:2024` | full paths that contain `2024` anywhere |
| `file:` or `folder:` | only files, or only folders |
| `whole:readme` | names that are exactly `readme` |
| `case:Report` | names that contain `Report` with this exact case |
| `regex:^img_\d+\.jpe?g$` | names that match a regular expression |
| `fuzzy:qrpt` | names that contain these letters in this order, with gaps |
| `size:>10mb` | files larger than 10 MB |
| `dm:today`, `dm:7d`, `dm:2024-05` | files modified today, in the last 7 days, or in May 2024 |

## Rules

- **Words.** Spaces separate terms, and every term must match (AND). A term matches anywhere in the name unless it uses wildcards or a modifier.
- **Wildcards.** `*` matches any run of characters and `?` matches one character. A term with a wildcard must match the whole name, as in Everything, so `*.pdf` does not match `notes.pdf.txt`. Put `*` at both ends to match anywhere: `*karta*`.
- **Quotes.** Double quotes keep spaces, `|`, `!` and `:` literal. Wildcards inside quotes still work, so `"karta*.jpg"` and `karta*.jpg` are the same search. To find a name that starts with `!`, quote it: `"!important"`.
- **OR.** `|` joins terms into a group where any one may match. OR binds tighter than AND: `photo jpg|png` means photo AND (jpg OR png). Spaces around `|` are allowed.
- **NOT.** `!` before a term excludes names that match it. A lone `!` is an ordinary character.
- **Paths.** A term that contains a path separator (`\` or `/` on Windows, `/` on macOS and Linux) is matched against the full path instead of the name. `path:` does the same for any term.
- **Ranking.** When the first plain word is the whole name, that result comes first. Names that start with it come next, in alphabetical order. Other matches follow in folder order.

## Modifiers

Write a modifier directly before its term, without a space. Modifiers can be combined, for example `case:path:Projects` or `!ext:tmp`.

| Modifier | Meaning |
| --- | --- |
| `ext:` | One or more extensions separated by `;` or `,`. A leading dot is optional, and wildcards are allowed: `ext:jp*g`. |
| `path:` | Match against the full path. |
| `whole:` | The whole name must equal the term. `wfn:` is a synonym. |
| `case:` | Match case exactly. |
| `regex:` | A [Rust regular expression](https://docs.rs/regex/latest/regex/#syntax) on the name, case-insensitive unless combined with `case:`. With `path:` it applies to the full path. |
| `fuzzy:` | The letters must appear in this order. Useful when you remember part of a name. |
| `file:` / `folder:` | Restrict results to files or to folders. `files:`, `dir:` and `folders:` also work. |
| `size:` | `size:>10mb`, `size:<=500kb`, `size:1mb..1gb`, `size:empty`. Units are `b`, `kb`, `mb`, `gb` and `tb`, each 1024 times the previous. |
| `dm:` | Date modified. `dm:today`, `dm:yesterday`, `dm:24h`, `dm:7d`, `dm:2w`, `dm:1y` for recent changes; `dm:2024`, `dm:2024-05`, `dm:2024-05-17` for a period; `dm:>2024-05-01`, `dm:<2024`, `dm:2024-01..2024-03` for comparisons and ranges. Dates use the local time zone. |

Modifier names are not case-sensitive. Text before a colon that is not a modifier, such as `C:` or `notes:draft`, is searched for literally.

## How it runs

The index keeps every name in memory as a compact, case-folded list, so plain words, wildcards, `ext:`, `regex:` and `fuzzy:` scan names directly, on several cores. Paths are rebuilt only for candidates. `case:` and path terms check candidates after the name scan.

`size:` and `dm:` read file details from disk at search time, because storing them would roughly double the index. Combine them with a name or folder term, as in `*.mkv size:>1gb`. A search that would have to check more than 100,000 files asks you to narrow it instead.

## Compared with other tools

| Tool | Approach | What SearchWiz takes from it |
| --- | --- | --- |
| [Everything](https://www.voidtools.com/support/everything/search_syntax/) | Space = AND, `\|` = OR binding tighter, `!` = NOT, whole-name wildcards, `ext:`, `path:`, `size:`, `dm:`, `regex:`, `case:`, `wfn:` | The operators and most modifier names, so Everything users feel at home |
| [fd](https://github.com/sharkdp/fd) | Regex by default, `--glob` for globs, smart case | Regex is opt-in with `regex:`, because file names are full of `.`, `(`, `[` and `+` that regex treats as syntax |
| [ripgrep globs](https://github.com/BurntSushi/ripgrep/blob/master/GUIDE.md) | `*`, `?`, `[ab]`, `{a,b}` | `*` and `?` only. Brackets are common in real names (`Photo [2].jpg`), so they stay literal |
| macOS Spotlight | Natural words, `kind:`, `date:` and metadata attributes | `file:`/`folder:` and relative dates like `dm:7d` |
| fzf | Fuzzy subsequence ranking | Available as `fuzzy:`, not the default, since fuzzy matching floods results in large indexes |

Smart case (case-sensitive only when the query has capitals, as in fd and ripgrep) is not used: people type capitals in file searches out of habit, and silently losing `report.pdf` when typing `Report` is a worse surprise than an explicit `case:`.
