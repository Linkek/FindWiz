#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{HashMap, VecDeque, hash_map::RandomState};
    use std::hash::BuildHasher;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use async_io::Timer;
    use async_lock::Mutex as AsyncMutex;
    use findwiz::index::{EntryKind, Index, SearchHit};
    use findwiz::service;
    use futures_lite::{StreamExt, future::race};
    use zbus::fdo;
    use zbus::zvariant::{OwnedValue, Str, Value};

    const BUS_NAME: &str = "io.github.linkek.findwiz.SearchProvider";
    const OBJECT_PATH: &str = "/io/github/linkek/findwiz/SearchProvider";
    const QUERY_LIMIT: usize = 512;
    const RESULT_LIMIT: usize = 12;
    const RECENT_SEARCHES: usize = 8;
    const QUERY_TIMEOUT: Duration = Duration::from_millis(100);
    const ACTIVATE_TIMEOUT: Duration = Duration::from_millis(500);

    type ResultMeta = HashMap<&'static str, OwnedValue>;
    type SearchResults = HashMap<String, SearchHit>;

    struct Provider {
        state: Option<PathBuf>,
        index_slot: Arc<AsyncMutex<()>>,
        latest_search: AtomicU64,
        nonce: u64,
        results: Mutex<VecDeque<SearchResults>>,
    }

    impl Provider {
        fn new() -> Self {
            Self {
                state: service::state_dir().ok(),
                index_slot: Arc::new(AsyncMutex::new(())),
                latest_search: AtomicU64::new(0),
                nonce: RandomState::new().hash_one(()),
                results: Mutex::new(VecDeque::new()),
            }
        }

        async fn index_work<T: Send + 'static>(
            &self,
            deadline: Instant,
            work: impl FnOnce(PathBuf) -> Option<T> + Send + 'static,
        ) -> Option<T> {
            let state = self.state.clone()?;
            let run = async {
                let slot = self.index_slot.lock_arc().await;
                if Instant::now() >= deadline {
                    return None;
                }
                blocking::unblock(move || {
                    let _slot = slot;
                    work(state)
                })
                .await
            };
            race(run, async {
                Timer::at(deadline).await;
                None
            })
            .await
        }

        async fn search(&self, terms: &[String]) -> Vec<String> {
            let number = self.latest_search.fetch_add(1, Ordering::Relaxed) + 1;
            let Some(query) = query_text(terms).filter(|query| !query.is_empty()) else {
                return Vec::new();
            };
            let deadline = Instant::now() + QUERY_TIMEOUT;
            let hits = self
                .index_work(deadline, move |state| {
                    indexed_hits(&state, &query, deadline)
                })
                .await;
            let Some(hits) = hits else {
                return Vec::new();
            };
            let mut recent = self.results.lock().expect("search cache poisoned");
            if self.latest_search.load(Ordering::Relaxed) != number {
                return Vec::new();
            }
            let mut identifiers = Vec::with_capacity(hits.len());
            let mut current = HashMap::with_capacity(hits.len());
            for hit in hits {
                let identifier = format!("{:x}:{number:x}:{:x}", self.nonce, identifiers.len());
                identifiers.push(identifier.clone());
                current.insert(identifier, hit);
            }
            if !current.is_empty() {
                recent.push_front(current);
                recent.truncate(RECENT_SEARCHES);
            }
            identifiers
        }
    }

    #[zbus::interface(name = "org.gnome.Shell.SearchProvider2")]
    impl Provider {
        async fn get_initial_result_set(&self, terms: Vec<String>) -> Vec<String> {
            self.search(&terms).await
        }

        async fn get_subsearch_result_set(
            &self,
            _previous_results: Vec<String>,
            terms: Vec<String>,
        ) -> Vec<String> {
            // Requery the index because the previous result set was limited.
            self.search(&terms).await
        }

        fn get_result_metas(&self, identifiers: Vec<String>) -> fdo::Result<Vec<ResultMeta>> {
            if identifiers.len() > RESULT_LIMIT {
                return Err(fdo::Error::InvalidArgs(
                    "Too many result identifiers.".into(),
                ));
            }
            let recent = self.results.lock().expect("search cache poisoned");
            identifiers
                .into_iter()
                .map(|id| {
                    let hit = recent.iter().find_map(|results| results.get(&id));
                    hit.map(|hit| result_meta(id, hit))
                        .ok_or_else(unknown_result)
                })
                .collect()
        }

        async fn activate_result(
            &self,
            identifier: String,
            _terms: Vec<String>,
            _timestamp: u32,
        ) -> fdo::Result<()> {
            let hit = self
                .results
                .lock()
                .expect("search cache poisoned")
                .iter()
                .find_map(|results| results.get(&identifier).cloned())
                .ok_or_else(unknown_result)?;
            let deadline = Instant::now() + ACTIVATE_TIMEOUT;
            let path = self
                .index_work(deadline, move |state| validate_hit(&state, hit))
                .await
                .ok_or_else(unknown_result)?;
            open_path(&path).map_err(|error| fdo::Error::Failed(error.to_string()))
        }

        fn launch_search(&self, terms: Vec<String>, _timestamp: u32) -> fdo::Result<()> {
            let query = query_text(&terms)
                .ok_or_else(|| fdo::Error::InvalidArgs("Search query is too long.".into()))?;
            let executable = std::env::current_exe()
                .map_err(|error| fdo::Error::Failed(error.to_string()))?
                .with_file_name("findwiz");
            launch(Command::new(executable).arg("--search").arg(query))
                .map_err(|error| fdo::Error::Failed(error.to_string()))
        }
    }

    fn query_text(terms: &[String]) -> Option<String> {
        let mut query = String::new();
        for term in terms
            .iter()
            .map(|term| term.trim())
            .filter(|term| !term.is_empty())
        {
            if !query.is_empty() {
                query.push(' ');
            }
            if term.len() > QUERY_LIMIT.saturating_sub(query.len()) {
                return None;
            }
            query.push_str(term);
        }
        Some(query)
    }

    fn in_roots(path: &Path, roots: &[PathBuf]) -> bool {
        path.is_absolute()
            && roots
                .iter()
                .any(|root| root.is_absolute() && root != path && path.starts_with(root))
    }

    fn indexed_hits(state: &Path, query: &str, deadline: Instant) -> Option<Vec<SearchHit>> {
        let settings = service::load_settings(state).ok()?;
        if settings.roots.is_empty() {
            return None;
        }
        let mut index =
            Index::open_read_only(&service::checked_db_path_for(state, &settings).ok()?).ok()?;
        let hits = index
            .search_with_deadline(query, RESULT_LIMIT, deadline)
            .ok()?;
        Some(
            hits.into_iter()
                .filter(|hit| {
                    matches!(hit.kind, EntryKind::File | EntryKind::Directory)
                        && in_roots(&hit.path, &settings.roots)
                })
                .collect(),
        )
    }

    fn validate_hit(state: &Path, hit: SearchHit) -> Option<PathBuf> {
        let settings = service::load_settings(state).ok()?;
        if !in_roots(&hit.path, &settings.roots) {
            return None;
        }
        let index =
            Index::open_read_only(&service::checked_db_path_for(state, &settings).ok()?).ok()?;
        if !index.contains_path(&hit.path).ok()? || hit.path.canonicalize().ok()? != hit.path {
            return None;
        }
        let current_type = hit.path.symlink_metadata().ok()?.file_type();
        match hit.kind {
            EntryKind::File if current_type.is_file() => Some(hit.path),
            EntryKind::Directory if current_type.is_dir() => Some(hit.path),
            _ => None,
        }
    }

    fn unknown_result() -> fdo::Error {
        fdo::Error::InvalidArgs("This result is no longer available.".into())
    }

    fn result_meta(id: String, hit: &SearchHit) -> ResultMeta {
        let name = hit.path.file_name().unwrap_or(hit.path.as_os_str());
        let icon = if matches!(hit.kind, EntryKind::Directory) {
            "folder"
        } else {
            "text-x-generic"
        };
        [
            ("id", id),
            ("name", name.to_string_lossy().into_owned()),
            ("description", hit.path.to_string_lossy().into_owned()),
            ("gicon", icon.to_owned()),
        ]
        .into_iter()
        .map(|(key, value)| {
            let value =
                OwnedValue::try_from(Value::Str(Str::from(value))).expect("D-Bus can own a string");
            (key, value)
        })
        .collect()
    }

    fn open_path(path: &Path) -> io::Result<()> {
        match launch(Command::new("gio").arg("open").arg(path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                launch(Command::new("xdg-open").arg(path))
            }
            result => result,
        }
    }

    fn launch(command: &mut Command) -> io::Result<()> {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::Builder::new()
            .name("findwiz-launch".into())
            .spawn(move || {
                let _ = child.wait();
            })?;
        Ok(())
    }

    pub fn run() -> zbus::Result<()> {
        if std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--version")
        {
            println!("findwiz-provider {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        async_io::block_on(async {
            let connection = zbus::connection::Builder::session()?
                .serve_at(OBJECT_PATH, Provider::new())?
                .name(BUS_NAME)?
                .build()
                .await?;
            let mut messages = zbus::MessageStream::from(&connection);
            while messages.next().await.is_some_and(|message| message.is_ok()) {}
            Ok(())
        })
    }
}

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("FindWiz GNOME search provider: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("The GNOME search provider requires Linux.");
    std::process::exit(1);
}
