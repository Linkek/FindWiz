use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum Encoded {
    Text(String),
    #[cfg(unix)]
    Unix {
        unix: Vec<u8>,
    },
    #[cfg(windows)]
    Windows {
        windows: Vec<u16>,
    },
}

impl Encoded {
    pub(crate) fn from_path(path: &Path) -> Self {
        if let Some(text) = path.to_str() {
            return Self::Text(text.to_owned());
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            Self::Unix {
                unix: path.as_os_str().as_bytes().to_vec(),
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            Self::Windows {
                windows: path.as_os_str().encode_wide().collect(),
            }
        }
    }

    pub(crate) fn into_path(self) -> PathBuf {
        match self {
            Self::Text(text) => text.into(),
            #[cfg(unix)]
            Self::Unix { unix } => {
                use std::os::unix::ffi::OsStringExt;
                std::ffi::OsString::from_vec(unix).into()
            }
            #[cfg(windows)]
            Self::Windows { windows } => {
                use std::os::windows::ffi::OsStringExt;
                std::ffi::OsString::from_wide(&windows).into()
            }
        }
    }
}

pub fn serialize<S: Serializer>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
    paths
        .iter()
        .map(|path| Encoded::from_path(path))
        .collect::<Vec<_>>()
        .serialize(serializer)
}

pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PathBuf>, D::Error> {
    Vec::<Encoded>::deserialize(deserializer)
        .map(|paths| paths.into_iter().map(Encoded::into_path).collect())
}

pub(crate) mod optional {
    use super::*;

    pub fn serialize<S: Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        path.as_deref()
            .map(Encoded::from_path)
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PathBuf>, D::Error> {
        Option::<Encoded>::deserialize(deserializer).map(|path| path.map(Encoded::into_path))
    }
}
