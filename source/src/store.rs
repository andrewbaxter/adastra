use {
    crate::{
        error::ApplyError,
        state::State,
    },
    serde_json::json,
};

pub trait StateStore: Send + Sync {
    fn load(&self) -> impl Future<Output = Result<(State, Revision), StoreError>> + Send;
    fn lock(&self, holder: &str) -> impl Future<Output = Result<(), StoreError>> + Send;
    fn save(&self, state: &State, revision: &Revision) -> impl Future<Output = Result<Revision, StoreError>> + Send;
    fn unlock(&self) -> impl Future<Output = Result<(), StoreError>> + Send;
}

pub fn decode(bytes: &[u8]) -> Result<State, StoreError> {
    let json =
        serde_json::from_slice(bytes).map_err(|e| StoreError::Corrupt(ApplyError::Corrupt(e.to_string())))?;
    return State::from_json(json).map_err(StoreError::Corrupt);
}

pub fn encode(state: &State) -> Vec<u8> {
    let mut out = serde_json::to_vec_pretty(&state.to_json()).expect("state json always serializes");
    out.push(b'\n');
    return out;
}

#[cfg(feature = "app")]
pub struct FileStore {
    path: std::path::PathBuf,
}

#[cfg(feature = "app")]
impl FileStore {
    fn lock_path(&self) -> std::path::PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".lock");
        return p.into();
    }

    pub fn new(path: impl Into<std::path::PathBuf>) -> FileStore {
        return FileStore { path: path.into() };
    }

    async fn read(&self) -> Result<Option<Vec<u8>>, StoreError> {
        return match tokio::fs::read(&self.path).await {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::Storage(format!("{}: {e}", self.path.display()))),
        };
    }

    fn revision(bytes: &Option<Vec<u8>>) -> Revision {
        use sha2::Digest;

        return Revision(bytes.as_ref().map(|b| format!("{:x}", sha2::Sha256::digest(b))));
    }
}

#[cfg(feature = "app")]
impl StateStore for FileStore {
    async fn load(&self) -> Result<(State, Revision), StoreError> {
        let bytes = self.read().await?;
        let state = match &bytes {
            Some(b) => decode(b)?,
            None => State::new(),
        };
        return Ok((state, Self::revision(&bytes)));
    }

    async fn lock(&self, holder: &str) -> Result<(), StoreError> {
        let path = self.lock_path();
        let created = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await;
        return match created {
            Ok(_) => tokio::fs::write(&path, holder)
                .await
                .map_err(|e| StoreError::Storage(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let held = tokio::fs::read_to_string(&path).await.unwrap_or_default();
                Err(StoreError::Locked(format!("{}: {held}", path.display())))
            },
            Err(e) => Err(StoreError::Storage(format!("{}: {e}", path.display()))),
        };
    }

    async fn save(&self, state: &State, revision: &Revision) -> Result<Revision, StoreError> {
        if Self::revision(&self.read().await?) != *revision {
            return Err(StoreError::Conflict);
        }
        let bytes = encode(state);
        let mut tmp = self.path.clone().into_os_string();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = std::path::PathBuf::from(tmp);
        let fail = |e: std::io::Error| StoreError::Storage(format!("{}: {e}", self.path.display()));
        tokio::fs::write(&tmp, &bytes).await.map_err(fail)?;
        tokio::fs::rename(&tmp, &self.path).await.map_err(fail)?;
        return Ok(Self::revision(&Some(bytes)));
    }

    async fn unlock(&self) -> Result<(), StoreError> {
        let path = self.lock_path();
        return match tokio::fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(StoreError::Storage(format!("{}: {e}", path.display()))),
        };
    }
}

pub fn holder(command: &str) -> String {
    let since =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    return json!({
        "command": command,
        "pid": std:: process:: id(),
        "since": since,
    }).to_string();
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Revision(pub Option<String>);

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the stored state changed since it was loaded; another run may have saved it")]
    Conflict,
    #[error("the stored state is invalid: {0}")]
    Corrupt(ApplyError),
    #[error("the state is locked by another run ({0}); if that run is gone, unlock it")]
    Locked(String),
    #[error("state storage failed: {0}")]
    Storage(String),
}
