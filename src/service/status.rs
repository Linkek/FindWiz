use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::{BackgroundEvent, background_running, write_atomic};
use crate::index::{IndexProgress, RebuildReport};
use crate::native_paths::Encoded;

const STATUS_FILE: &str = "background-status.json";
const WRITE_INTERVAL: Duration = Duration::from_millis(250);

/// Latest observation published by the owner of the background writer lock.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BackgroundStatus {
    #[serde(with = "crate::native_paths::optional")]
    pub checking: Option<PathBuf>,
    pub progress: Option<IndexProgress>,
    #[serde(
        serialize_with = "serialize_paths",
        deserialize_with = "deserialize_paths"
    )]
    pub unavailable: Vec<(PathBuf, String)>,
    pub report: Option<RebuildReport>,
    pub report_updated_at: Option<SystemTime>,
    pub failure: Option<String>,
    pub updated_at: Option<SystemTime>,
}

pub fn background_status(dir: &Path) -> io::Result<Option<BackgroundStatus>> {
    let data = match fs::read(dir.join(STATUS_FILE)) {
        Ok(data) => data,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !background_running(dir)? {
        return Ok(None);
    }
    serde_json::from_slice(&data)
        .map(Some)
        .map_err(io::Error::other)
}

pub(super) struct StatusSink {
    path: PathBuf,
    status: BackgroundStatus,
    last_write: Option<Instant>,
}

impl StatusSink {
    pub(super) fn new(dir: &Path) -> Self {
        let mut sink = Self {
            path: dir.join(STATUS_FILE),
            status: BackgroundStatus::default(),
            last_write: None,
        };
        sink.publish();
        sink.last_write = None;
        sink
    }

    pub(super) fn record(&mut self, event: &BackgroundEvent) {
        match event {
            BackgroundEvent::Checking(path) => {
                if self.status.checking == *path {
                    return;
                }
                self.status.checking.clone_from(path);
            }
            BackgroundEvent::Progress(progress) => {
                self.status.checking = None;
                self.status.progress = Some(progress.clone());
                if self
                    .last_write
                    .is_some_and(|last| last.elapsed() < WRITE_INTERVAL)
                {
                    return;
                }
            }
            BackgroundEvent::Unavailable(roots) => {
                self.status.unavailable.clone_from(roots);
                self.status.checking = None;
                self.status.progress = None;
                self.status.report = None;
                self.status.report_updated_at = None;
                self.status.failure = None;
                self.publish();
                self.last_write = None;
                return;
            }
            BackgroundEvent::Updated(Some(report)) => {
                self.status.checking = None;
                self.status.progress = None;
                self.status.report = Some(report.clone());
                self.status.report_updated_at = Some(SystemTime::now());
                self.status.failure = None;
            }
            BackgroundEvent::Failed(error) => {
                self.status.checking = None;
                self.status.progress = None;
                self.status.failure = Some(error.clone());
            }
            BackgroundEvent::Updated(None) => {
                if self.status.checking.take().is_none() {
                    return;
                }
            }
        }
        self.publish();
    }

    fn publish(&mut self) {
        self.status.updated_at = Some(SystemTime::now());
        self.last_write = Some(Instant::now());
        if let Ok(data) = serde_json::to_vec(&self.status) {
            let _ = write_atomic(&self.path, &data);
        }
    }
}

impl Drop for StatusSink {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn serialize_paths<S: Serializer>(
    paths: &[(PathBuf, String)],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    paths
        .iter()
        .map(|(path, message)| (Encoded::from_path(path), message))
        .collect::<Vec<_>>()
        .serialize(serializer)
}

fn deserialize_paths<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<(PathBuf, String)>, D::Error> {
    Vec::<(Encoded, String)>::deserialize(deserializer).map(|paths| {
        paths
            .into_iter()
            .map(|(path, message)| (path.into_path(), message))
            .collect()
    })
}
