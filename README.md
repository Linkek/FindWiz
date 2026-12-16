<p align="center"><img src=".github/wiz-mark.svg" width="96" height="96" alt=""></p>
<h1 align="center">SearchWiz</h1>
<p align="center">Find that file or folder from the few letters you remember, with an index that stays on your computer.</p>

## Install

**[Download the universal installer for SearchWiz (.ewz)](https://github.com/BatchRouter/StartWiz/releases/latest/download/SearchWiz-Setup.ewz)**

Windows x64 · macOS Intel and Apple Silicon · Linux x64.

Open the file with [ExeWiz](https://github.com/BatchRouter/ExeWiz). StartWiz opens with SearchWiz selected and downloads it after you confirm. You can also use a native download below. [Installer SHA-256 checksums](https://github.com/BatchRouter/StartWiz/releases/latest/download/SHA256SUMS)

[Download offline app (.ewz)](https://github.com/BatchRouter/StartWiz/releases/download/v0.3.0/SearchWiz.ewz). Run the downloaded app with [ExeWiz 0.5.0](https://batchrouter.github.io/ExeWiz/#download). [Offline app SHA-256](https://github.com/BatchRouter/StartWiz/releases/download/v0.3.0/SHA256SUMS)

---

Choose the command for your platform. It downloads the latest release, checks the package against the release’s SHA-256 manifest, and installs SearchWiz for your account.

### Windows x64

Run this in Windows PowerShell 5.1 or PowerShell 7.

```powershell
irm https://batchrouter.github.io/SearchWiz/install.ps1 | iex
```

<a id="linux-x64"></a>
<a id="macos-12-or-later"></a>

### Linux x64 and macOS 12 or later
Use Terminal with curl, sh, tar and a SHA-256 tool. On macOS, the script chooses Intel or Apple Silicon and places SearchWiz in ~/Applications. The commands go into ~/.local/bin.

```sh
curl -fsSL https://batchrouter.github.io/SearchWiz/install.sh | sh
```

The installers include the desktop app and the [command-line tool](#command-line). Read the [PowerShell installer](install.ps1) or [shell installer](install.sh).

<details>
<summary>All platform downloads and installer options</summary>

### Downloads

| System | Install | Portable |
| --- | --- | --- |
| Windows x64 | [Setup EXE](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-windows-x64-setup.exe) | [ZIP](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-windows-x64-portable.zip) |
| macOS with Apple Silicon | [Universal DMG](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-macos-universal.dmg) · [Apple Silicon DMG](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-macos-apple-silicon.dmg) | [Apple Silicon tar archive](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-macos-apple-silicon.tar.gz) |
| macOS with Intel | [Universal DMG](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-macos-universal.dmg) · [Intel DMG](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-macos-intel.dmg) | [Intel tar archive](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-macos-intel.tar.gz) |
| Linux x64 | [DEB](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-linux-x64.deb) · [RPM](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-linux-x64.rpm) | [Tar archive](https://github.com/BatchRouter/SearchWiz/releases/latest/download/searchwiz-linux-x64.tar.gz) |

- **Windows.** Run the setup EXE, or extract the ZIP and open `searchwiz.exe`.
- **macOS.** Open a DMG and drag SearchWiz into Applications, or extract the tar archive and open `SearchWiz.app`.
- **Linux.** Run `sudo apt install ./searchwiz-linux-x64.deb` on Debian-based systems or `sudo dnf install ./searchwiz-linux-x64.rpm` on Fedora. From the extracted tar archive, run `./searchwiz`.

### Scripted installation

The quick-install commands above fetch these same scripts. You can also download a script from the release, compare its hash with the release manifest, and run it yourself. Either way, the script installs the latest release by default and checks the package it downloads against the same manifest.

| System | Script | Run after downloading |
| --- | --- | --- |
| Windows x64 | [install.ps1](https://github.com/BatchRouter/SearchWiz/releases/latest/download/install.ps1) | `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1` |
| macOS and Linux | [install.sh](https://github.com/BatchRouter/SearchWiz/releases/latest/download/install.sh) | `sh ./install.sh` |

**Pick a release or show the setup wizard.** `irm | iex` can’t pass parameters, so run the script as a script block instead:

```powershell
& ([scriptblock]::Create((irm https://batchrouter.github.io/SearchWiz/install.ps1))) -Version v0.4.4 -Interactive
```

Or set `$env:SEARCHWIZ_VERSION = 'v0.4.4'` (and `$env:SEARCHWIZ_INTERACTIVE = '1'`) before running the quick-install command. On macOS and Linux, use `curl -fsSL https://batchrouter.github.io/SearchWiz/install.sh | sh -s -- --version v0.4.4`.

**“install.ps1 is not digitally signed”?** Windows marks downloaded files, and the common `RemoteSigned` execution policy then refuses to run them as scripts. The quick-install command isn’t affected, because it never saves a file. For a downloaded copy, either run it with a one-off bypass, `powershell -NoProfile -ExecutionPolicy Bypass -File .\install.ps1`, or clear the download mark with `Unblock-File .\install.ps1` and then run `.\install.ps1`.

For an older FindWiz version, use the installer script attached to the [FindWiz release](https://github.com/BatchRouter/SearchWiz/releases/tag/v0.2.2) and pass its tag. For 0.2.2, use `-Version v0.2.2` in PowerShell or `--version v0.2.2` with the shell installer.

On macOS, use the website command for reinstalls and updates. The archived v0.3.0 shell script could leave an old installation marker behind. The current installer uses a separate lock so the marker does not block it.

### Upgrade from FindWiz

SearchWiz reopens your existing settings and index, including custom index storage. Quit FindWiz before upgrading and stop any `findwiz-cli background` or `fwz background` process you started in a terminal. On Windows, use **Quit FindWiz** from its notification-area menu. Upgrade with the same installation method you used for FindWiz.

- **Windows.** Run SearchWiz Setup. It uses the existing installation directory, updates the sign-in entry if it was enabled, and adds a SearchWiz Start menu shortcut.
- **macOS.** Rerun the shell installer for an existing installation under ~/Applications. For a manual upgrade, quit FindWiz, rename the new bundle to `FindWiz.app` before copying it into your Applications folder, and replace the old bundle there. This keeps existing shortcuts and sign-in startup working. To switch the filename to `SearchWiz.app` later, update any scripts that open the bundle and re-enable sign-in startup in SearchWiz. If you enabled login startup, sign out and back in after upgrading to restart the indexer.
- **Linux.** Install the SearchWiz DEB or RPM to replace the FindWiz package. For user installs, rerun the shell installer to update the existing application launcher and commands. Sign out and back in after upgrading to restart any login indexer or GNOME search provider.

The packages preserve the legacy command names **findwiz-cli** and **fwz**. The app accepts **SEARCHWIZ_STATE_DIR** and falls back to **FINDWIZ_STATE_DIR**. New installations also use the original per-user data directories and the .findwiz-index name for custom storage.

### Release notes and verification

Compare the downloaded file’s SHA-256 hash with the entry for that filename in the manifest. Use `Get-FileHash` in PowerShell, `shasum -a 256` on macOS, or `sha256sum` on Linux. [Release notes](https://github.com/BatchRouter/SearchWiz/releases/latest) · [SHA-256 manifest](https://github.com/BatchRouter/SearchWiz/releases/latest/download/SHA256SUMS) · [Build from source](#build-from-source)

<details>
<summary>Platform requirements and signing</summary>

- **Windows.** Setup installs for the current user, adds a Start menu shortcut, and puts the command-line tool on the user’s `PATH`. The Windows executables are unsigned, so SmartScreen may show a prompt.
- **Linux.** The x64 packages are built on Ubuntu 22.04. Install the DEB or RPM package for GNOME Activities search.
- **macOS.** SearchWiz requires macOS 12 or later. The app bundles are ad-hoc signed and ship without Apple notarization. For a Gatekeeper prompt, see [Apple’s instructions for opening an app from an unidentified developer](https://support.apple.com/en-us/102445).

</details>

**Windows x64 · alternative with Scoop**

```powershell
scoop install https://raw.githubusercontent.com/BatchRouter/StartWiz/main/bucket/searchwiz.json
```

</details>

[Website](https://batchrouter.github.io/SearchWiz/) · [Downloads](https://github.com/BatchRouter/SearchWiz/releases) · [Docs](https://batchrouter.github.io/DocWiz/searchwiz/) · [Contribute](CONTRIBUTING.md)

![The sample query project matches four names, including Project brief.pdf in Documents / Studio and project-cover.png in Pictures / Studio.](docs/media/readme.png)

Type what you remember, such as **project**, and use the matching paths to tell a brief, a folder, and an image apart. Search from the desktop app or run the same query with `srw` on Windows, macOS, or Linux. [Try filename search](https://batchrouter.github.io/SearchWiz/#demo).

## Quick start

### Search your files

1. **Choose where to search.** On first launch, select one or more local or network drives. You can also use **Suggested folders**, **Browse…**, or enter an absolute folder path and choose **Add**. On Windows you can enter a UNC share such as `\\NAS\Documents`. On macOS or Linux, connect to the share in your operating system and choose its mounted directory.
2. **Start indexing and search.** Choose **Start indexing**, then type part of a filename or folder name. Search ignores case, and results appear while entries are still being indexed. The footer shows the entry, folder, and skip counts and the location being scanned.

   Several words must all appear in the name. Use `*.pdf` or `karta*.jpg` for wildcards, `jpg|png` for either, `!tmp` to exclude, and `ext:`, `path:`, `regex:`, `size:` or `dm:` to refine. See the [search syntax](docs/search-syntax.md) for every option.
3. **Manage your sources.** Open **Settings** and use **Search sources** to change what SearchWiz indexes, then choose **Save sources**. Use **Rebuild index** to rescan your saved sources. To start over, remove all sources and choose **Clear index**.

The desktop app and the command line share one local index for your account. SearchWiz records names and file locations without opening file contents. Saved sources load automatically when SearchWiz opens. The indexer watches for changes while it runs and refreshes sources periodically when it cannot watch them. A rebuild keeps the existing results available while the new index is prepared.

If a drive or share is offline, click the offline count in the footer to see which sources to reconnect. On macOS and Linux, enable **Keep the index updated after I sign in** in **Settings** to start indexing in the background when you sign in.

### Command line

Use `searchwiz-cli` or its shortcut `srw`. Both commands use the same local index.

```sh
srw index "$HOME/Documents" "$HOME/Pictures"
srw search "project brief"
srw search "karta*.jpg"
srw search "ext:pdf;docx report dm:2024"
srw --json search "report"
srw status
```

**Where to find it.** The Windows setup, the DEB and RPM packages, and the shell installers put both commands on your `PATH`. On Windows, open a new terminal after installing to pick up the installer’s `PATH` change. The shell installer adds them under `~/.local/bin`. From a portable download, run them from the extracted folder or add that folder to your `PATH`. On macOS, both live in `SearchWiz.app/Contents/MacOS/`.

| Command | Action |
| --- | --- |
| `index <folder> [more folders…]` | Save the folders to search and build the index. |
| `search <query> [--limit N]` | Print up to 100 matching paths by default. Put `--json` before `search` for structured output. |
| `roots` or `roots suggested` | Show the current folders or suggested folders. |
| `status` | Report the current index state. |
| `storage show` | Show the active index folder and database path. |
| `storage move <folder>` | Move the index to a local folder. Quote paths that contain spaces. |
| `storage move --default` | Move the index back to the default per-user location. |
| `storage compact` | Reclaim unused space in the current index. Compaction may need temporary free space on the index drive. |
| `rebuild` | Refresh the index using saved folders. |
| `background` | Watch folders and update the index in the current terminal. |
| `startup status`, `startup enable`, `startup disable` | Check or change whether the indexer starts when you sign in. |

On Windows, `srw windows-search status <folder>` checks whether a folder is in the Windows Search index scope. Use `srw windows-search include <folder>` to request inclusion.

<a name="what-it-does"></a>

## Features

The desktop app follows the palette selected in [ShellWiz](https://github.com/BatchRouter/ShellWiz) under **Personalization → Themes**. Changes apply while the app is open. Without a shared preference, or with **Use each app’s original colors** enabled, SearchWiz uses its own palette.

SearchWiz keeps a local index of filenames, folder names, and their locations. Your file contents stay unopened.

### Choose where to store the index

Under **Index storage** on the first-run screen or in **Settings**, choose **Choose index folder…**. Pick a writable local folder where you want SearchWiz to keep the database. Choose **Start indexing** on first run or **Save storage** in Settings. If you also changed your search sources, choose **Save changes**. **Use default** selects the original per-user location.

If you already have an index, SearchWiz compacts it and verifies the new copy before switching to it. Your selected search sources carry over. The desktop app, background indexer, and command line share the active index. SearchWiz creates a `.findwiz-index` subfolder in a custom location. **Index storage** shows your selection and the space used by the index when available.

If SearchWiz cannot remove the previous index after a move, `srw storage show` (or `searchwiz-cli storage show`) includes the path to the retained copy.

### Quick search on Windows

Press **Ctrl+Shift+K** or click the SearchWiz icon in the Windows notification area. Type to search, use the arrow keys to select a result, and press **Enter** to open it. Press **Esc** or switch to another window to dismiss quick search.

In **Settings** under **Global shortcut**, choose **Change shortcut**, type a combination such as `Ctrl+Alt+K`, and choose **Save shortcut**. If the combination is in use, SearchWiz keeps the previous shortcut. Choose **Reset shortcut** to restore the default.

Choose **Open SearchWiz** in quick search or from the notification-area icon’s right-click menu to show the full window. Closing that window leaves SearchWiz running in the notification area. Choose **Quit SearchWiz** from the icon’s menu to exit. Enable **Start SearchWiz when I sign in** in **Settings** to start SearchWiz in the notification area after you sign in to Windows.

### Search from your desktop launcher

**Windows.** The installer registers a Start menu shortcut you can find with **Win+S**. To make an existing local folder eligible for taskbar file results, explicitly include it in Windows Search. Windows maintains that index and controls when those results appear. [Windows Search setup and permissions](docs/windows-search.md)

**GNOME.** Install the DEB or RPM package and build your SearchWiz index. Open Activities with the Super key and type part of a filename. SearchWiz searches the existing index for that phrase, ignoring case. If SearchWiz doesn’t appear in results, check **Settings → Search** and enable SearchWiz. Sign out and back in if GNOME needs to reload the provider.

## Research and benchmarks

SearchWiz stores the index as a compact tree of names in SQLite, which keeps incremental writes, atomic updates, and search results that stay available while the index changes. Searches scan an in-memory copy of the names on several cores. The [design research](docs/design-research.md) covers the alternatives and the update strategy.

On a real index with 8,748,782 entries, the database shrank from **3.80 GB** in FindWiz 0.2 and **2.22 GB** in SearchWiz 0.3.1 to **70 MB**, converted in place in 22 seconds. Searches on that index took 7–54 ms, and the loaded tree uses about 42 bytes of memory per entry. Selective searches are a few milliseconds slower than with the old trigram index, and one-character searches are much faster. See the [complete results and limits](docs/performance.md) and [commands to reproduce them](docs/performance.md#reproduce-the-comparison).

## Build from source

Install the current [stable Rust toolchain](https://rustup.rs/). On Windows, use the MSVC Rust toolchain and Visual Studio C++ Build Tools. On macOS, install the Xcode Command Line Tools. On Ubuntu, follow the **Install Linux build and smoke-test dependencies** step in the [build workflow](.github/workflows/native-release.yml).

```sh
git clone https://github.com/BatchRouter/SearchWiz.git
cd SearchWiz
cargo build --locked --release --bin searchwiz --bin searchwiz-cli --bin srw
cargo build --locked --release --no-default-features --bin searchwiz-cli --bin srw
```

The second command builds just the command line. Binaries are written to `target/release` by default.

<a name="spacewiz"></a>

## The Wiz family

Find installers and setup guides for the Wiz family at [StartWiz](https://batchrouter.github.io/StartWiz/). SearchWiz is a [BatchRouter](https://batchrouter.com/) project.

| Tool | What it does | Terminal commands |
| --- | --- | --- |
| [SpaceWiz](https://batchrouter.github.io/SpaceWiz/) | Shows what’s taking up space with a clickable disk map | `spacewiz-scan` · `swz` |
| **SearchWiz** (you are here) | Finds files by name from an index you control | `searchwiz-cli` · `srw` |
| [CopyWiz](https://batchrouter.github.io/CopyWiz/) | Copies files and can verify the destination bytes | `copywiz` · `cwz` |
| [ZipWiz](https://batchrouter.github.io/ZipWiz/) | Creates and manages archives | `zipwiz` |
| [McpWiz](https://batchrouter.github.io/McpWiz/) | Connects MCP clients to the Wiz tools | `mcpwiz` |
| [CoreWiz](https://batchrouter.github.io/CoreWiz/) | Provides shared Rust components for the Wiz family | — |

## License

SearchWiz is licensed under the [Apache License 2.0](LICENSE). See the [NOTICE](NOTICE) for project attribution. Third-party components retain their own licenses, included in the release packages.
