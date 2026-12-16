use super::*;
use std::fs;

fn fixture() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    (temp, base)
}

fn file(path: impl AsRef<Path>) {
    fs::write(path, b"sample").unwrap();
}

#[test]
fn durable_literal_unicode_search_and_ranking() {
    let (_temp, base) = fixture();
    let root = base.join("files");
    fs::create_dir(&root).unwrap();
    for name in [
        "xreport.txt",
        "Report.v2.txt",
        "Report",
        "Café.ts",
        "Straße [daily].md",
        "x+todo!mail.txt",
    ] {
        file(root.join(name));
    }
    fs::create_dir(root.join("old report backup")).unwrap();
    let db = base.join("index.sqlite");
    let cancel = AtomicBool::new(false);
    let mut index = Index::open(&db).unwrap();
    assert_eq!(
        index
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap()
            .entries,
        7
    );
    drop(index);

    let index = Index::open_read_only(&db).unwrap();
    assert_eq!(index.roots().unwrap(), vec![root.clone()]);
    assert_eq!(
        index.stats().unwrap(),
        IndexStats {
            roots: 1,
            entries: 7
        }
    );
    let reports = index.search("REPORT", 3).unwrap();
    assert_eq!(reports[0].path, root.join("Report"));
    assert_eq!(reports[1].path, root.join("Report.v2.txt"));
    assert!(matches!(
        reports[2].kind,
        EntryKind::Directory | EntryKind::File
    ));
    assert_eq!(
        index.search("fe\u{301}.T", 10).unwrap()[0].path,
        root.join("Café.ts")
    );
    assert!(index.search("cafe", 10).unwrap().is_empty());
    assert_eq!(
        index.search("RASSE [", 10).unwrap()[0].path,
        root.join("Straße [daily].md")
    );
    assert_eq!(
        index.search("+to", 10).unwrap()[0].path,
        root.join("x+todo!mail.txt")
    );
    assert_eq!(
        index.search("!", 10).unwrap()[0].path,
        root.join("x+todo!mail.txt")
    );
    assert!(index.search("\" OR filename", 10).unwrap().is_empty());
    assert!(index.search("files", 10).unwrap().is_empty());
    assert!(index.search("", 10).unwrap().is_empty());
    assert!(index.search("report", 0).unwrap().is_empty());
    assert!(index.contains_path(&root.join("Report")).unwrap());
    assert!(!index.contains_path(&root.join("report")).unwrap());
}

#[test]
fn nested_roots_index_each_path_once_and_refresh_without_other_roots() {
    let (_temp, base) = fixture();
    let outer = base.join("outside");
    let nested = outer.join("selected");
    fs::create_dir_all(&nested).unwrap();
    file(outer.join("outside-report.txt"));
    file(nested.join("inside-report.txt"));
    let mut index = Index::open(&base.join("index.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    let report = index
        .rebuild(&[nested.clone(), outer.clone(), nested.clone()], &cancel)
        .unwrap();
    assert_eq!(report.roots, 2);
    assert_eq!(report.entries, 3);
    assert_eq!(index.search("report", 10).unwrap().len(), 2);

    fs::rename(
        nested.join("inside-report.txt"),
        nested.join("new-notes.txt"),
    )
    .unwrap();
    assert_eq!(index.refresh_root(&nested, &cancel).unwrap().entries, 1);
    assert_eq!(
        index.search("report", 10).unwrap()[0].path,
        outer.join("outside-report.txt")
    );
    assert_eq!(
        index.search("notes", 10).unwrap()[0].path,
        nested.join("new-notes.txt")
    );
    assert_eq!(
        index.stats().unwrap(),
        IndexStats {
            roots: 2,
            entries: 3
        }
    );
}

#[test]
fn failed_or_cancelled_replacement_preserves_visible_index() {
    let (_temp, base) = fixture();
    let old = base.join("old");
    let new = base.join("new");
    fs::create_dir(&old).unwrap();
    fs::create_dir(&new).unwrap();
    file(old.join("original.bin"));
    for i in 0..1030 {
        file(new.join(format!("replacement-{i:04}.bin")));
    }
    let db = base.join("index.sqlite");
    let mut writer = Index::open(&db).unwrap();
    let cancel = AtomicBool::new(false);
    writer.rebuild(std::slice::from_ref(&old), &cancel).unwrap();
    let reader = Index::open_read_only(&db).unwrap();
    let missing = writer.rebuild(&[base.join("missing")], &cancel);
    assert!(matches!(missing, Err(IndexError::Root { .. })));
    let result = writer.rebuild_with_progress(std::slice::from_ref(&new), &cancel, |entries| {
        assert_eq!(entries, 1024);
        assert_eq!(reader.stats().unwrap().entries, 1);
        assert_eq!(reader.search("original", 10).unwrap().len(), 1);
        assert!(reader.search("replacement-", 10).unwrap().is_empty());
        cancel.store(true, Ordering::Relaxed);
    });
    assert!(matches!(result, Err(IndexError::Cancelled)));
    assert_eq!(reader.roots().unwrap(), vec![old]);
    assert_eq!(reader.stats().unwrap().entries, 1);
    assert!(reader.search("replacement-", 10).unwrap().is_empty());

    cancel.store(false, Ordering::Relaxed);
    writer.rebuild(&[new], &cancel).unwrap();
    assert_eq!(reader.stats().unwrap().entries, 1030);
    assert_eq!(reader.search("replacement", 10).unwrap().len(), 10);
    assert!(reader.search("original", 10).unwrap().is_empty());
}

#[test]
fn first_scan_is_searchable_midscan_and_restarts_after_interruption() {
    let (_temp, base) = fixture();
    let root = base.join("files");
    fs::create_dir(&root).unwrap();
    for i in 0..200 {
        file(root.join(format!("live-proof-{i:04}.txt")));
    }
    let db = base.join("index.sqlite");
    let cancel = AtomicBool::new(false);
    let mut writer = Index::open(&db).unwrap();
    let reader = Index::open_read_only(&db).unwrap();
    let before = reader.revision().unwrap();
    let mut partial = Vec::new();
    let result = writer.rebuild_live(std::slice::from_ref(&root), &cancel, |progress| {
        if progress.visible {
            assert!(progress.current_path.as_ref().unwrap().starts_with(&root));
            assert_eq!(progress.directories, 1);
            assert!((1..200).contains(&progress.entries));
            assert_eq!(reader.stats().unwrap().entries, progress.entries);
            assert_ne!(before, reader.revision().unwrap());
            partial = reader.search("proof", 200).unwrap();
            assert_eq!(partial.len() as u64, progress.entries);
            cancel.store(true, Ordering::Relaxed);
        }
    });
    assert!(matches!(result, Err(IndexError::Cancelled)));
    drop(writer);

    let removed = &partial[0].path;
    fs::remove_file(removed).unwrap();
    file(root.join("new-after-stop.txt"));
    let mut writer = Index::open(&db).unwrap();
    cancel.store(false, Ordering::Relaxed);
    assert!(matches!(
        writer.apply_file_changes(std::slice::from_ref(removed), &cancel),
        Err(IndexError::IncompleteIndex)
    ));
    let mut recovered_midscan = false;
    let report = writer
        .rebuild_live(std::slice::from_ref(&root), &cancel, |progress| {
            if progress.visible && progress.entries < 200 {
                recovered_midscan = true;
                assert!(!reader.contains_path(removed).unwrap());
            }
        })
        .unwrap();
    assert!(recovered_midscan);
    assert_eq!(report.entries, 200);
    assert_eq!(reader.search("proof", 200).unwrap().len(), 199);
    assert_eq!(reader.search("after-stop", 10).unwrap().len(), 1);
}

#[test]
fn a_superseded_initial_scan_cannot_write_into_the_winning_snapshot() {
    let (_temp, base) = fixture();
    let first = base.join("first");
    let second = base.join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    for i in 0..200 {
        file(first.join(format!("first-only-{i:04}.txt")));
    }
    file(second.join("second-only.txt"));
    let db = base.join("index.sqlite");
    let cancel = AtomicBool::new(false);
    let mut writer = Index::open(&db).unwrap();
    let mut competing = Index::open(&db).unwrap();
    let result = writer.rebuild_live(&[first], &cancel, |progress| {
        if progress.visible {
            competing
                .rebuild_live(std::slice::from_ref(&second), &cancel, |_| {})
                .unwrap();
        }
    });
    assert!(matches!(result, Err(IndexError::Superseded)));
    assert_eq!(competing.roots().unwrap(), vec![second]);
    assert_eq!(competing.search("only", 10).unwrap().len(), 1);
    assert!(!competing.search("second-only", 10).unwrap().is_empty());
}

#[test]
fn cumulative_exclusions_apply_to_rebuilds_and_file_updates() {
    let (_temp, base) = fixture();
    let root = base.join("scan");
    let profile = root.join("profile");
    let storage_parent = root.join("storage-parent");
    let storage = storage_parent.join(".searchwiz");
    fs::create_dir_all(&profile).unwrap();
    fs::create_dir_all(&storage).unwrap();
    let profile_file = profile.join("exclude-profile.txt");
    let storage_file = storage.join("exclude-storage.txt");
    let sibling_file = storage_parent.join("keep-sibling.txt");
    for path in [&profile_file, &storage_file, &sibling_file] {
        file(path);
    }

    let mut index = Index::open(&storage.join("index.sqlite3")).unwrap();
    index.exclude_directory(&profile).unwrap();
    index.exclude_directory(&storage).unwrap();
    let cancel = AtomicBool::new(false);
    index.rebuild(std::slice::from_ref(&root), &cancel).unwrap();
    assert!(index.search("exclude", 10).unwrap().is_empty());
    assert!(index.contains_path(&sibling_file).unwrap());

    let new_profile = profile.join("exclude-new-profile.txt");
    let new_storage = storage.join("exclude-new-storage.txt");
    file(&new_profile);
    file(&new_storage);
    assert_eq!(
        index
            .apply_file_changes(&[new_profile, new_storage], &cancel)
            .unwrap(),
        FileChanges::Applied { changed: 0 }
    );
    index.refresh_root(&root, &cancel).unwrap();
    assert!(index.search("exclude", 10).unwrap().is_empty());
    index.rebuild_live(&[root], &cancel, |_| {}).unwrap();
    assert!(index.search("exclude", 10).unwrap().is_empty());
    assert!(index.contains_path(&sibling_file).unwrap());
}

#[test]
fn apply_file_creates_edits_deletes_and_a_pair_of_rename_endpoints() {
    let (_temp, base) = fixture();
    let root = base.join("scan");
    let state = root.join("service-data");
    fs::create_dir_all(&state).unwrap();
    let old = root.join("old-report.txt");
    let renamed = root.join("new-paper.txt");
    let extra = root.join("another-file.txt");
    file(&old);
    let mut index = Index::open(&state.join("index.sqlite")).unwrap();
    index.exclude_directory(&state).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        index
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap()
            .entries,
        1
    );
    assert!(index.search("sqlite", 10).unwrap().is_empty());

    fs::write(&old, b"different contents").unwrap();
    assert_eq!(
        index
            .apply_file_changes(std::slice::from_ref(&old), &cancel)
            .unwrap(),
        FileChanges::Applied { changed: 0 }
    );
    fs::rename(&old, &renamed).unwrap();
    assert_eq!(
        index
            .apply_file_changes(&[old.clone(), renamed.clone(), old.clone()], &cancel)
            .unwrap(),
        FileChanges::Applied { changed: 2 }
    );
    assert!(index.search("report", 10).unwrap().is_empty());
    assert_eq!(index.search("paper", 10).unwrap()[0].path, renamed);

    file(&extra);
    fs::create_dir(root.join("new-dir")).unwrap();
    assert_eq!(
        index
            .apply_file_changes(&[extra.clone(), root.join("new-dir")], &cancel)
            .unwrap(),
        FileChanges::RebuildRequired
    );
    assert!(index.search("another", 10).unwrap().is_empty());
    assert_eq!(
        index
            .apply_file_changes(std::slice::from_ref(&extra), &cancel)
            .unwrap(),
        FileChanges::Applied { changed: 1 }
    );
    assert_eq!(index.stats().unwrap().entries, 2);
    fs::remove_file(extra.clone()).unwrap();
    assert_eq!(
        index.apply_file_changes(&[extra], &cancel).unwrap(),
        FileChanges::Applied { changed: 1 }
    );
    assert_eq!(index.stats().unwrap().entries, 1);
}

#[test]
fn a_reused_entry_id_is_never_found_under_its_old_folder() {
    let (_temp, base) = fixture();
    let root = base.join("scan");
    let first = root.join("first");
    let second = root.join("second");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    file(first.join("shared.txt"));
    let mut index = Index::open(&base.join("index.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    index.rebuild(std::slice::from_ref(&root), &cancel).unwrap();
    // Free the ID in one transaction, then reuse it under another folder.
    fs::remove_file(first.join("shared.txt")).unwrap();
    let deleted = [first.join("shared.txt")];
    assert_eq!(
        index.apply_file_changes(&deleted, &cancel).unwrap(),
        FileChanges::Applied { changed: 1 }
    );
    file(second.join("shared.txt"));
    let created = [second.join("shared.txt")];
    assert_eq!(
        index.apply_file_changes(&created, &cancel).unwrap(),
        FileChanges::Applied { changed: 1 }
    );
    assert_eq!(
        index.apply_file_changes(&deleted, &cancel).unwrap(),
        FileChanges::Applied { changed: 0 }
    );
    let hits = index.search("shared", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, second.join("shared.txt"));
}

#[test]
fn read_only_open_does_not_create_and_deadline_is_enforced() {
    let (_temp, base) = fixture();
    let db = base.join("index.sqlite");
    assert!(Index::open_read_only(&db).is_err());
    assert!(!db.exists());
    drop(Index::open(&db).unwrap());
    let mut index = Index::open_read_only(&db).unwrap();
    assert!(matches!(
        index.search_with_deadline("file", 10, Instant::now()),
        Err(IndexError::TimedOut)
    ));
    assert!(
        index
            .search_with_deadline("file", 10, Instant::now() + Duration::from_secs(1))
            .unwrap()
            .is_empty()
    );
}

#[cfg(unix)]
#[test]
fn database_parent_alias_is_supported_without_following_a_linked_database_leaf() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (_temp, base) = fixture();
    let state = base.join("private-state");
    fs::create_dir(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    let alias = base.join("state-alias");
    symlink(&state, &alias).unwrap();
    let db = alias.join("index.sqlite");
    let mut index = Index::open(&db).unwrap();
    index.exclude_directory(&alias).unwrap();
    assert_eq!(
        Index::open_read_only(&db).unwrap().stats().unwrap().entries,
        0
    );
    let leaf = alias.join("linked.sqlite");
    symlink(state.join("index.sqlite"), &leaf).unwrap();
    assert!(matches!(
        Index::open(&leaf),
        Err(IndexError::DatabasePath { .. })
    ));
    assert!(matches!(
        Index::open_read_only(&leaf),
        Err(IndexError::DatabasePath { .. })
    ));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_selected_root_resolves_parent_alias_and_rejects_leaf_link() {
    use std::os::unix::fs::symlink;

    let (_temp, base) = fixture();
    let physical = base.join("physical");
    let files = physical.join("files");
    fs::create_dir_all(&files).unwrap();
    file(files.join("macos-proof.txt"));
    let alias = base.join("alias");
    symlink(&physical, &alias).unwrap();
    let mut index = Index::open(&base.join("index.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        index
            .rebuild(&[alias.join("files")], &cancel)
            .unwrap()
            .entries,
        1
    );
    assert_eq!(
        index.search("macos-proof", 10).unwrap()[0].path,
        files.join("macos-proof.txt")
    );
    assert!(matches!(
        index.rebuild(&[alias], &cancel),
        Err(IndexError::Root { .. })
    ));
}

#[cfg(unix)]
#[test]
fn unix_links_are_not_followed() {
    use std::os::unix::fs::symlink;

    let (_temp, base) = fixture();
    let root = base.join("scan");
    let outside = base.join("other");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&outside).unwrap();
    file(outside.join("out-of-scope.txt"));
    symlink(&outside, root.join("escape-dir")).unwrap();
    symlink(&root, root.join("loop-dir")).unwrap();
    let mut index = Index::open(&base.join("index.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        index
            .rebuild(std::slice::from_ref(&root), &cancel)
            .unwrap()
            .entries,
        2
    );
    assert_eq!(
        index.search("escape", 10).unwrap()[0].kind,
        EntryKind::Symlink
    );
    assert!(index.search("out-of-scope", 10).unwrap().is_empty());
    assert!(matches!(
        index.rebuild(&[root.join("escape-dir")], &cancel),
        Err(IndexError::Root { .. })
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_paths_with_non_utf8_names_are_lossless() {
    use std::os::unix::ffi::OsStringExt;

    let (_temp, base) = fixture();
    let root = base.join("scan");
    fs::create_dir(&root).unwrap();
    let native = root.join(OsString::from_vec(b"invalid-\xfe-name.txt".to_vec()));
    file(&native);
    let mut index = Index::open(&base.join("index.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(index.rebuild(&[root], &cancel).unwrap().entries, 1);
    assert_eq!(index.search("invalid-�", 10).unwrap()[0].path, native);
}

#[cfg(windows)]
#[test]
fn windows_root_alias_is_deduplicated_and_case_change_reconciles() {
    let (_temp, base) = fixture();
    let root = base.join("ScanFolder");
    let alias = base.join("scanfolder");
    fs::create_dir(&root).unwrap();
    let upper = root.join("Exact-Name.txt");
    file(&upper);
    if !alias.is_dir() {
        // A Windows directory can opt into case-sensitive names.
        return;
    }
    let mut index = Index::open(&base.join("index.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    let report = index.rebuild(&[root.clone(), alias], &cancel).unwrap();
    assert_eq!(report.roots, 1);
    let lower = root.join("exact-name.txt");
    fs::rename(&upper, &lower).unwrap();
    assert_eq!(
        index
            .apply_file_changes(&[upper, lower.clone()], &cancel)
            .unwrap(),
        FileChanges::RebuildRequired
    );
    index.refresh_root(&root, &cancel).unwrap();
    assert_eq!(index.search("exact-name.txt", 10).unwrap()[0].path, lower);
}

#[cfg(windows)]
#[test]
#[ignore = "requires a writable SMB fixture in SEARCHWIZ_TEST_UNC_DIR"]
fn windows_unc_crawl_and_file_delta() {
    let share = PathBuf::from(std::env::var_os("SEARCHWIZ_TEST_UNC_DIR").unwrap());
    assert!(Mounts::read().is_network(&share));
    let remote_fixture = tempfile::tempdir_in(share).unwrap();
    let (_temp, base) = fixture();
    let root = remote_fixture.path();
    let nested = root.join("nested");
    fs::create_dir(&nested).unwrap();
    let original = nested.join("unique-remote-original.txt");
    let renamed = nested.join("unique-remote-renamed.txt");
    file(&original);
    let mut index = Index::open(&base.join("index.sqlite")).unwrap();
    let cancel = AtomicBool::new(false);
    let report = index.rebuild(&[root.to_path_buf()], &cancel).unwrap();
    assert_eq!(report.entries, 2);
    assert_eq!(
        index.search("remote-original", 10).unwrap()[0].path,
        original
    );

    fs::rename(&original, &renamed).unwrap();
    assert_eq!(
        index
            .apply_file_changes(&[original, renamed.clone()], &cancel)
            .unwrap(),
        FileChanges::Applied { changed: 2 },
    );
    assert!(index.search("remote-original", 10).unwrap().is_empty());
    assert_eq!(index.search("remote-renamed", 10).unwrap()[0].path, renamed);
}

#[cfg(windows)]
#[test]
fn windows_state_directory_identity_omits_its_own_entry() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("files");
    let state = root.join("PrivateCache");
    let alias = root.join("PRIVATECACHE");
    fs::create_dir_all(&state).unwrap();
    file(root.join("keep.txt"));
    if !alias.is_dir() {
        return;
    }
    let mut index = Index::open(&alias.join("index.sqlite")).unwrap();
    index.exclude_directory(&alias).unwrap();
    let cancel = AtomicBool::new(false);
    assert_eq!(index.rebuild(&[root], &cancel).unwrap().entries, 1);
    assert!(index.search("privatecache", 10).unwrap().is_empty());
    assert!(index.search("sqlite", 10).unwrap().is_empty());
}

/// Insert `count` files below `root` directly through the tree writer.
fn bulk_files(index: &mut Index, root: &Path, names: impl Iterator<Item = String>) -> u64 {
    let tx = index
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    tx.execute(
        "INSERT INTO roots(path, entry_count) VALUES(?1, 0)",
        [path_bytes(root)],
    )
    .unwrap();
    let id = tx.last_insert_rowid();
    let tree = index.tree.get_mut();
    tree.refresh(&tx).unwrap();
    let mut edit = Edit::new(tree);
    let node = edit.insert_root(id);
    let mut count = 0;
    for name in names {
        edit.insert(node, name.as_bytes(), EntryKind::File);
        edit.maybe_spill(&tx).unwrap();
        count += 1;
    }
    tx.execute(
        "UPDATE roots SET entry_count=?1 WHERE id=?2",
        params![count as i64, id],
    )
    .unwrap();
    edit.flush(&tx).unwrap();
    tx.commit().unwrap();
    edit.install(&index.db).unwrap();
    count
}

fn median_and_max(mut samples: Vec<Duration>) -> (Duration, Duration) {
    samples.sort_unstable();
    (samples[samples.len() / 2], samples[samples.len() - 1])
}

#[test]
#[ignore = "synthetic release-profile index benchmark"]
fn benchmark_persistent_search_and_file_deltas() {
    let temp = std::env::var_os("SEARCHWIZ_BENCH_DIR")
        .map_or_else(tempfile::tempdir, |dir| {
            tempfile::tempdir_in(PathBuf::from(dir))
        })
        .unwrap();
    let base = temp.path().canonicalize().unwrap();
    let db = base.join("index.sqlite");
    let root = base.join("files");
    fs::create_dir(&root).unwrap();
    let n: usize = std::env::var("SEARCHWIZ_BENCH_ENTRIES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(100_000);

    let mut index = Index::open(&db).unwrap();
    let start = Instant::now();
    let names = (0..n)
        .map(|i| format!("storage-file-{i:09}-documents.txt"))
        .chain(std::iter::once("2010-spidermoon-αß.pdf".to_owned()));
    bulk_files(&mut index, &root, names);
    index
        .db
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(index);
    println!(
        "{n} synthetic entries built and checkpointed in {:.2?}, index {} bytes",
        start.elapsed(),
        fs::metadata(&db).unwrap().len()
    );
    let reopen = Instant::now();
    let mut index = Index::open(&db).unwrap();
    index.search("warm-up", 1).unwrap();
    println!(
        "fresh connection opened and loaded in {:.2?}",
        reopen.elapsed()
    );
    for (query, expected) in [
        ("spidermoon-α", 1),
        ("storage-file-", 80),
        ("TORAGE", 80),
        ("¤", 0),
        ("*.pdf", 1),
        ("storage-file-*1-documents.txt", 80),
        ("regex:file-0+1-", 1),
    ] {
        let mut samples = Vec::new();
        for _ in 0..15 {
            let now = Instant::now();
            assert_eq!(index.search(query, 80).unwrap().len(), expected, "{query}");
            samples.push(now.elapsed());
        }
        let (median, max) = median_and_max(samples);
        println!("{query:?}: median {median:.2?}, max {max:.2?}");
    }

    let cancel = AtomicBool::new(false);
    let old = root.join("delta-created.txt");
    let new = root.join("renamed-delta.txt");
    let mut samples = Vec::new();
    for _ in 0..15 {
        file(&old);
        assert_eq!(
            index
                .apply_file_changes(std::slice::from_ref(&old), &cancel)
                .unwrap(),
            FileChanges::Applied { changed: 1 }
        );
        fs::rename(&old, &new).unwrap();
        let now = Instant::now();
        assert_eq!(
            index
                .apply_file_changes(&[old.clone(), new.clone()], &cancel)
                .unwrap(),
            FileChanges::Applied { changed: 2 }
        );
        samples.push(now.elapsed());
        fs::remove_file(&new).unwrap();
        assert_eq!(
            index
                .apply_file_changes(std::slice::from_ref(&new), &cancel)
                .unwrap(),
            FileChanges::Applied { changed: 1 }
        );
    }
    let (median, max) = median_and_max(samples);
    println!("two-path rename delta: median {median:.2?}, max {max:.2?}");
}

/// Rebuild a tree from a list of `kind<TAB>path` lines, such as an export of
/// a real index, and report size and search speed. Nothing is read from the
/// listed paths. Set SEARCHWIZ_BENCH_PATHS to the list.
#[test]
#[ignore = "requires SEARCHWIZ_BENCH_PATHS"]
fn benchmark_exported_path_list() {
    use std::collections::HashMap;
    use std::io::BufRead;
    let list = PathBuf::from(std::env::var_os("SEARCHWIZ_BENCH_PATHS").unwrap());
    let temp = std::env::var_os("SEARCHWIZ_BENCH_DIR")
        .map_or_else(tempfile::tempdir, |dir| {
            tempfile::tempdir_in(PathBuf::from(dir))
        })
        .unwrap();
    let db = temp.path().join("index.sqlite");
    let mut index = Index::open(&db).unwrap();
    let start = Instant::now();
    let tx = index
        .db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let tree = index.tree.get_mut();
    tree.refresh(&tx).unwrap();
    let mut edit = Edit::new(tree);
    let mut folders: HashMap<PathBuf, (u32, i64)> = HashMap::new();
    let mut counts: HashMap<i64, i64> = HashMap::new();
    let mut entries = 0u64;
    let reader = std::io::BufReader::new(fs::File::open(&list).unwrap());
    for line in reader.lines() {
        let line = line.unwrap();
        let Some((kind, path)) = line.split_once('\t') else {
            continue;
        };
        let path = PathBuf::from(path);
        let kind = match kind {
            "0" => EntryKind::File,
            "1" => EntryKind::Directory,
            "2" => EntryKind::Symlink,
            _ => EntryKind::Other,
        };
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            continue;
        };
        let (parent, root) = match folders.get(parent) {
            Some(&found) => found,
            None => {
                tx.execute("INSERT INTO roots(path) VALUES(?1)", [path_bytes(parent)])
                    .unwrap();
                let root = tx.last_insert_rowid();
                let node = edit.insert_root(root);
                folders.insert(parent.to_path_buf(), (node, root));
                (node, root)
            }
        };
        let id = edit.insert(parent, &tree::name_bytes(name), kind);
        *counts.entry(root).or_default() += 1;
        if kind == EntryKind::Directory {
            folders.insert(path, (id, root));
        }
        edit.maybe_spill(&tx).unwrap();
        entries += 1;
    }
    for (root, count) in counts {
        tx.execute(
            "UPDATE roots SET entry_count=?1 WHERE id=?2",
            params![count, root],
        )
        .unwrap();
    }
    edit.flush(&tx).unwrap();
    tx.commit().unwrap();
    edit.install(&index.db).unwrap();
    drop(folders);
    index
        .db
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let built = start.elapsed();
    let size = fs::metadata(&db).unwrap().len();
    println!(
        "{entries} entries built in {built:.2?}; database {size} bytes, {:.2} bytes per entry",
        size as f64 / entries as f64
    );
    drop(index);
    let open = Instant::now();
    let index = Index::open_read_only(&db).unwrap();
    index.search("warm-up", 1).unwrap();
    println!("fresh reader opened and loaded in {:.2?}", open.elapsed());
    let memory = index.tree.borrow().memory_bytes();
    println!(
        "in-memory segments: {memory} bytes, {:.2} bytes per entry",
        memory as f64 / entries as f64
    );
    let queries: Vec<String> = std::env::var("SEARCHWIZ_BENCH_QUERIES")
        .map(|text| text.split(';').map(str::to_owned).collect())
        .unwrap_or_else(|_| {
            [
                "readme",
                "e",
                "zz",
                "*.pdf",
                "karta*.jpg",
                "ext:jpg;png",
                "report 2024",
                "node_modules\\lodash",
                "regex:^img_\\d+\\.jpe?g$",
                "qqqqxyz",
            ]
            .map(str::to_owned)
            .to_vec()
        });
    for query in queries {
        let mut samples = Vec::new();
        let mut found = 0;
        for _ in 0..9 {
            let now = Instant::now();
            found = index.search(&query, 80).unwrap().len();
            samples.push(now.elapsed());
        }
        let (median, max) = median_and_max(samples);
        println!("{query:?}: {found} hits, median {median:.2?}, max {max:.2?}");
    }
}

/// Convert a copy of an older index in place and report time and size. Set
/// SEARCHWIZ_BENCH_UPGRADE to the copy; it is modified.
#[test]
#[ignore = "requires SEARCHWIZ_BENCH_UPGRADE"]
fn benchmark_legacy_upgrade() {
    let db = PathBuf::from(std::env::var_os("SEARCHWIZ_BENCH_UPGRADE").unwrap());
    let size = |path: &Path| {
        ["", "-wal"].iter().fold(0, |total, suffix| {
            let mut name = path.as_os_str().to_owned();
            name.push(suffix);
            total + fs::metadata(name).map_or(0, |info| info.len())
        })
    };
    let before = size(&db);
    let started = Instant::now();
    let index = Index::open(&db).unwrap();
    let elapsed = started.elapsed();
    let stats = index.stats().unwrap();
    drop(index);
    println!(
        "{} entries converted in {elapsed:.2?}; {before} bytes before, {} bytes after",
        stats.entries,
        size(&db)
    );
    let reader = Index::open_read_only(&db).unwrap();
    let started = Instant::now();
    let hits = reader.search("readme", 80).unwrap();
    println!(
        "first search after conversion: {} hits in {:.2?}",
        hits.len(),
        started.elapsed()
    );
}
