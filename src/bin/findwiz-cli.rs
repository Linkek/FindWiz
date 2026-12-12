use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};

use findwiz::index::{EntryKind, Index, RebuildReport};
use findwiz::service::{self, ServiceError};

const HELP: &str = "FindWiz searches a local filename index.

Usage: findwiz-cli [--json] [--state-dir DIR] COMMAND
       fwz [--json] [--state-dir DIR] COMMAND

  index DIR [DIR ...]        Choose roots and build the index
  rebuild                    Refresh the index for the saved roots
  search QUERY [--limit N]   Search the current index (default limit: 100)
  roots [suggested]          Show configured roots or suggested folders
  status                     Show counts and background-service state
  storage show               Show where the index is stored
  storage move DIR           Move the index to an existing folder
  storage move --default     Move the index to its default location
  background                 Watch saved roots and refresh the index
  startup status             Check sign-in startup registration
  startup enable|disable     Register or unregister at sign-in
  windows-search status DIR  Check Windows Search scope for a folder
  windows-search include DIR Add a folder to the Windows Search scope
  --version                  Show the FindWiz version

Pass -- before arguments that start with a hyphen.";

#[derive(Default)]
struct Options {
    state: Option<PathBuf>,
    limit: Option<usize>,
    args: Vec<OsString>,
    default_storage: bool,
    help: bool,
    version: bool,
}

struct Output {
    data: Value,
    text: String,
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let json = args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json");
    match parse(args).and_then(|options| run(&options)) {
        Ok(Some(output)) => {
            let result = if json {
                writeln!(io::stdout().lock(), "{}", output.data)
            } else {
                writeln!(io::stdout().lock(), "{}", output.text)
            };
            match result {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("FindWiz could not write the result: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        Ok(None) => ExitCode::SUCCESS,
        Err(error) => {
            if json {
                eprintln!("{}", json!({"error": error.to_string()}));
            } else {
                eprintln!("FindWiz: {}", safe_text(&error.to_string()));
            }
            ExitCode::FAILURE
        }
    }
}

fn parse(args: Vec<OsString>) -> Result<Options, ServiceError> {
    let mut options = Options::default();
    let mut literal = false;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if !literal {
            match arg.to_str() {
                Some("--") => {
                    literal = true;
                    continue;
                }
                Some("--json") => {
                    continue;
                }
                Some("--help" | "-h") => {
                    options.help = true;
                    continue;
                }
                Some("--version" | "-V") => {
                    options.version = true;
                    continue;
                }
                Some("--state-dir") => {
                    let path =
                        PathBuf::from(args.next().ok_or("--state-dir requires a directory")?);
                    if !path.is_absolute() {
                        return Err("--state-dir requires an absolute directory".into());
                    }
                    options.state = Some(path);
                    continue;
                }
                Some("--limit") => {
                    let limit = args
                        .next()
                        .and_then(|value| value.to_str()?.parse::<usize>().ok())
                        .filter(|&value| value > 0)
                        .ok_or("--limit requires a positive integer")?;
                    options.limit = Some(limit);
                    continue;
                }
                Some("--default") => {
                    options.default_storage = true;
                    continue;
                }
                Some(flag) if flag.starts_with('-') => {
                    return Err(format!("Unknown option {flag}. See --help.").into());
                }
                _ => (),
            }
        }
        options.args.push(arg);
    }
    Ok(options)
}

fn run(options: &Options) -> Result<Option<Output>, ServiceError> {
    if options.version {
        let version = env!("CARGO_PKG_VERSION");
        return Ok(Some(Output {
            data: json!({"version": version}),
            text: format!("findwiz-cli {version}"),
        }));
    }
    if options.help || options.args.is_empty() {
        return Ok(Some(Output {
            data: json!({"help": HELP}),
            text: HELP.to_owned(),
        }));
    }
    let command = options.args[0]
        .to_str()
        .ok_or("Expected a FindWiz command. See --help.")?;
    let args = &options.args[1..];
    if options.limit.is_some() && command != "search" {
        return Err("--limit is only for search".into());
    }
    if options.default_storage && !(command == "storage" && args == ["move"]) {
        return Err("--default is only for storage move without a folder".into());
    }
    if command == "startup" {
        return startup(options, args).map(Some);
    }
    if command == "windows-search" {
        return windows_search(args).map(Some);
    }
    let dir = match &options.state {
        Some(dir) => dir.clone(),
        None => service::state_dir()?,
    };
    let cancel = AtomicBool::new(false);
    let output = match command {
        "index" if !args.is_empty() => {
            let roots =
                service::resolve_roots(&args.iter().map(PathBuf::from).collect::<Vec<_>>())?;
            let expected = service::load_settings(&dir)?;
            let mut settings = expected.clone();
            settings.roots.clone_from(&roots);
            service::save_settings_if_current(&dir, &expected, &settings)?;
            report(service::refresh_once(&dir, &roots, &cancel)?)
        }
        "rebuild" if args.is_empty() => {
            let settings = service::load_settings(&dir)?;
            report(service::refresh_once(&dir, &settings.roots, &cancel)?)
        }
        "search" if args.len() == 1 => {
            let query = args[0]
                .to_str()
                .ok_or("Search queries must be valid Unicode text.")?;
            search(&dir, query, options.limit.unwrap_or(100))?
        }
        "roots" if args.is_empty() => roots(&service::load_settings(&dir)?.roots),
        "roots" if args.len() == 1 && args[0] == "suggested" => roots(&service::suggested_roots()),
        "status" if args.is_empty() => status(&dir)?,
        "storage" => storage(&dir, args, options.default_storage)?,
        "background" if args.is_empty() => {
            service::run_background(&dir, &cancel)?;
            return Ok(None);
        }
        _ => {
            return Err(
                format!("Unknown command or invalid arguments for {command}. See --help.").into(),
            );
        }
    };
    Ok(Some(output))
}

fn roots(paths: &[PathBuf]) -> Output {
    Output {
        data: json!({"roots": paths.iter().map(|path| path_json(path)).collect::<Vec<_>>() }),
        text: paths
            .iter()
            .map(|path| safe_text(&path.to_string_lossy()))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn status(dir: &Path) -> Result<Output, ServiceError> {
    let settings = service::load_settings(dir)?;
    let db = service::checked_db_path_for(dir, &settings)?;
    let (indexed_roots, entries) = if db.try_exists()? {
        let stats = Index::open_read_only(&db)?.stats()?;
        (stats.roots, stats.entries)
    } else {
        (0, 0)
    };
    let running = service::background_running(dir)?;
    Ok(Output {
        data: json!({
            "roots": settings.roots.len(),
            "indexed_roots": indexed_roots,
            "entries": entries,
            "background_running": running,
            "database": path_json(&service::db_path_for(dir, &settings)),
        }),
        text: format!(
            "{} configured roots · {indexed_roots} indexed roots · {entries} entries\nBackground index: {}",
            settings.roots.len(),
            if running { "running" } else { "stopped" },
        ),
    })
}

fn storage(dir: &Path, args: &[OsString], default_storage: bool) -> Result<Output, ServiceError> {
    let destination = match args {
        [action] if action == "show" => None,
        [action, folder] if action == "move" => Some(Some(std::path::absolute(folder)?)),
        [action] if action == "move" && default_storage => Some(None),
        _ => return Err("Expected storage show, move DIR, or move --default.".into()),
    };
    let mut settings = service::load_settings(dir)?;
    if let Some(destination) = destination {
        let mut next = settings.clone();
        next.index_directory = destination;
        service::save_settings_if_current(dir, &settings, &next)?;
        settings = service::load_settings(dir)?;
    }
    let database = service::db_path_for(dir, &settings);
    let index_directory = database
        .parent()
        .ok_or("The index has no parent directory.")?;
    let mut output = Output {
        data: json!({
            "index_directory": path_json(index_directory),
            "database": path_json(&database),
            "using_default": settings.index_directory.is_none(),
        }),
        text: format!(
            "Index directory\n  {}\nDatabase\n  {}",
            safe_text(&index_directory.to_string_lossy()),
            safe_text(&database.to_string_lossy()),
        ),
    };
    if let Some(retained) = service::retained_copy(dir)? {
        output.data["retained_copy"] = path_json(&retained);
        output
            .text
            .push_str("\nPrevious index copy retained at\n  ");
        output
            .text
            .push_str(&safe_text(&retained.to_string_lossy()));
    }
    Ok(output)
}

fn report(report: RebuildReport) -> Output {
    let summary = format!(
        "{} roots · {} indexed entries · {} skipped",
        report.roots, report.entries, report.skipped,
    );
    let text = std::iter::once(summary)
        .chain(report.issues.iter().map(|issue| safe_text(issue)))
        .collect::<Vec<_>>()
        .join("\n");
    Output {
        data: json!({
            "roots": report.roots,
            "entries": report.entries,
            "skipped": report.skipped,
            "issues": report.issues,
        }),
        text,
    }
}

fn search(dir: &Path, query: &str, limit: usize) -> Result<Output, ServiceError> {
    let db = service::configured_db_path(dir)?;
    let hits = if db.try_exists()? {
        Index::open_read_only(&db)?.search(query, limit)?
    } else {
        Vec::new()
    };
    let data: Vec<_> = hits
        .iter()
        .map(|hit| {
            let mut item = path_json(&hit.path);
            item["kind"] = json!(match hit.kind {
                EntryKind::File => "file",
                EntryKind::Directory => "directory",
                EntryKind::Symlink => "symlink",
                EntryKind::Other => "other",
            });
            item
        })
        .collect();
    Ok(Output {
        text: hits
            .iter()
            .map(|hit| safe_text(&hit.path.to_string_lossy()))
            .collect::<Vec<_>>()
            .join("\n"),
        data: json!({"results": data}),
    })
}

fn path_json(path: &Path) -> Value {
    let mut result = json!({"path": path.to_string_lossy()});
    if path.to_str().is_none() {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            result["path_bytes"] = json!(path.as_os_str().as_bytes());
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            result["path_utf16"] = json!(path.as_os_str().encode_wide().collect::<Vec<_>>());
        }
    }
    result
}

fn startup(options: &Options, args: &[OsString]) -> Result<Output, ServiceError> {
    match args {
        [arg] if arg == "status" => (),
        [arg]
            if arg == "enable"
                && options.state.is_none()
                && std::env::var_os("FINDWIZ_STATE_DIR").is_none() =>
        {
            let cli = std::env::current_exe()?;
            #[cfg(unix)]
            let cli = cli.canonicalize()?;
            let filename = format!("findwiz{}", std::env::consts::EXE_SUFFIX);
            let gui = cli.with_file_name(filename);
            service::set_login_startup(true, &gui)?;
        }
        [arg]
            if arg == "disable"
                && options.state.is_none()
                && std::env::var_os("FINDWIZ_STATE_DIR").is_none() =>
        {
            service::set_login_startup(false, Path::new(""))?;
        }
        [arg] if arg == "enable" || arg == "disable" => {
            return Err(
                "Sign-in startup can only be changed when using the default state directory."
                    .into(),
            );
        }
        _ => return Err("Expected startup status, enable, or disable.".into()),
    }
    let enabled = service::login_state()?;
    Ok(Output {
        data: json!({"enabled": enabled}),
        text: format!(
            "Sign-in startup is {}.",
            if enabled { "enabled" } else { "disabled" }
        ),
    })
}

fn windows_search(args: &[OsString]) -> Result<Output, ServiceError> {
    let [action, root] = args else {
        return Err("Expected windows-search status DIR or windows-search include DIR.".into());
    };
    let path = std::path::absolute(root)?;
    match action.to_str() {
        Some("status") => (),
        Some("include") => findwiz::windows_search::include_folder(&path)?,
        _ => {
            return Err("Expected windows-search status DIR or windows-search include DIR.".into());
        }
    }
    let included = findwiz::windows_search::folder_included(&path)?;
    Ok(Output {
        data: json!({"folder": path_json(&path), "included": included}),
        text: format!(
            "Windows Search scope {} {}.",
            if included { "includes" } else { "excludes" },
            safe_text(&path.to_string_lossy()),
        ),
    })
}

fn safe_text(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_control() {
            output.extend(character.escape_debug());
        } else {
            output.push(character);
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_work_before_or_after_the_command_and_respect_literal_arguments() {
        let options = parse(
            ["--json", "search", "--limit", "3", "--", "-target"]
                .map(Into::into)
                .to_vec(),
        )
        .unwrap();
        assert_eq!(options.limit, Some(3));
        assert_eq!(options.args, ["search", "-target"]);
        assert!(
            parse(
                ["search", "target", "--limit", "0"]
                    .map(Into::into)
                    .to_vec()
            )
            .is_err()
        );
    }

    #[test]
    fn searching_an_empty_state_does_not_create_the_database() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("not-created");
        let output = search(&state, "sample", 3).unwrap();
        assert_eq!(output.data, json!({"results": []}));
        assert!(!state.exists());
    }

    #[test]
    fn storage_show_reports_the_default_without_creating_state() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("not-created");
        let output = storage(&state, &["show".into()], false).unwrap();
        assert_eq!(
            output.data,
            json!({
                "using_default": true,
                "index_directory": path_json(&state),
                "database": path_json(&state.join("index.sqlite3")),
            })
        );
        assert!(!state.exists());
    }

    #[test]
    fn storage_move_migrates_v1_and_preserves_the_location_when_indexing() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let files = temp.path().join("files");
        let destination = temp.path().join("storage with spaces");
        let sample = files.join("sample-note.txt");
        std::fs::create_dir(&files).unwrap();
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(&sample, b"").unwrap();
        let invoke = |args| {
            run(&Options {
                state: Some(state.clone()),
                ..parse(args).unwrap()
            })
            .map(|output| output.unwrap().data)
        };
        invoke(vec!["index".into(), files.clone().into_os_string()]).unwrap();
        let original = service::configured_db_path(&state).unwrap();
        // Restore the V1 lookup schema so an accidental writable open would upgrade it.
        rusqlite::Connection::open(&original)
            .unwrap()
            .execute_batch(
                "DROP TRIGGER unique_path_at_insert;
                 DROP TRIGGER unique_path_at_update;
                 DROP INDEX entries_by_path_key;
                 CREATE UNIQUE INDEX entries_by_path ON entries(path);
                 PRAGMA user_version=1;",
            )
            .unwrap();
        let invalid = invoke(vec![
            "storage".into(),
            "move".into(),
            sample.clone().into_os_string(),
        ]);
        assert!(invalid.is_err());
        assert_eq!(service::configured_db_path(&state).unwrap(), original);
        let schema_version = |path: &Path| {
            rusqlite::Connection::open(path)
                .unwrap()
                .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
                .unwrap()
        };
        assert_eq!(schema_version(&original), 1);

        let moved = invoke(vec![
            "storage".into(),
            "move".into(),
            destination.clone().into_os_string(),
        ])
        .unwrap();
        let database = service::configured_db_path(&state).unwrap();
        let reported = destination.join(".findwiz-index").join("index.sqlite3");
        assert_eq!(moved["database"], path_json(&reported));
        assert_eq!(
            moved["index_directory"],
            path_json(reported.parent().unwrap())
        );
        assert_eq!(moved["using_default"], false);
        assert_eq!(database, reported.canonicalize().unwrap());
        assert_eq!(schema_version(&database), 2);
        assert!(!original.exists(), "move result {moved}");
        let status = invoke(vec!["status".into()]).unwrap();
        assert_eq!(status["database"], moved["database"]);
        assert_eq!(status["roots"], 1);
        assert_eq!(
            invoke(vec!["search".into(), "sample-note".into()]).unwrap()["results"][0]["kind"],
            "file"
        );
        invoke(vec!["index".into(), files.into_os_string()]).unwrap();
        assert_eq!(service::configured_db_path(&state).unwrap(), database);
        assert!(!original.exists());

        let reset = invoke(vec!["storage".into(), "move".into(), "--default".into()]).unwrap();
        assert_eq!(reset["database"], path_json(&state.join("index.sqlite3")));
        assert_eq!(reset["using_default"], true);
        assert!(!database.exists());
    }
}
