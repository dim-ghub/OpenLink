//! Per-user protected storage for this PC's secrets: the server's TLS private key, which is this
//! PC's identity to headsets (a Disco headset remembers the certificate made from it and keeps
//! its own trust; the PC stores nothing about the headset). Kept in the Secret Service (GNOME
//! Keyring, KWallet) via `keyring-core` and its zbus Secret Service store. Nothing here is ever written to the repository,
//! logs or CI artifacts.
//!
//! Headless fallback: a `0600` file in the user's state directory, used only
//! when the operator explicitly sets `OPENLINK_STORE=file`. It is
//! access-controlled but **not encrypted**; the choice is never made silently.
//! If protected storage is unavailable and the fallback is not requested, the
//! operation fails with guidance instead of degrading.

use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use keyring_core::Error as KeyringError;

use thiserror::Error;

const SERVICE: &str = "openlink";

#[derive(Debug, Error)]
pub enum StoreError {
    /// Protected storage cannot be used; the message says what to do.
    #[error("{0}")]
    Unavailable(String),
    #[error("a stored secret is unreadable ({0}); run `openlink forget` and pair again")]
    Corrupt(String),
    #[error("credential storage failed: {0}")]
    Io(String),
}

/// Which secret a store slot holds. Each slot is a separate OS credential or file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// The server's TLS private key.
    ServerKey,
}

impl Slot {
    fn account(self) -> &'static str {
        match self {
            Slot::ServerKey => "server-identity",
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Slot::ServerKey => "identity",
        }
    }
}

/// Raw protected storage for one opaque secret.
pub trait RawStore {
    fn get(&self) -> Result<Option<Vec<u8>>, StoreError>;
    fn put(&self, bytes: &[u8]) -> Result<(), StoreError>;
    /// Returns whether a secret existed.
    fn remove(&self) -> Result<bool, StoreError>;
}

/// OS-protected storage.
#[derive(Debug)]
pub struct KeyringStore {
    account: String,
}

impl KeyringStore {
    /// Use a specific account name (a slot, or a test-only name that never touches a real key).
    pub fn with_account(account: impl Into<String>) -> Self {
        Self {
            account: account.into(),
        }
    }

    fn entry(&self) -> Result<keyring_core::Entry, StoreError> {
        if STORE_READY.is_err() {
            return Err(map_keyring(KeyringError::NoDefaultStore));
        }
        keyring_core::Entry::new(SERVICE, &self.account).map_err(map_keyring)
    }
}

/// Installs the Secret Service store once, on first use.
static STORE_READY: LazyLock<Result<(), KeyringError>> = LazyLock::new(|| {
    let store = zbus_secret_service_keyring_store::Store::new()?;
    keyring_core::set_default_store(store);
    Ok(())
});

fn map_keyring(e: KeyringError) -> StoreError {
    match e {
        KeyringError::NoDefaultStore | KeyringError::NoStorageAccess(_) => StoreError::Unavailable(
            "Protected credential storage is unavailable. On Linux, start a Secret Service provider \
             (for example GNOME Keyring or KWallet) and unlock it. On a headless machine you can \
             opt in to a user-only file with OPENLINK_STORE=file; it is not encrypted."
                .into(),
        ),
        other => StoreError::Io(other.to_string()),
    }
}

impl RawStore for KeyringStore {
    fn get(&self) -> Result<Option<Vec<u8>>, StoreError> {
        match self.entry()?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(e) => Err(map_keyring(e)),
        }
    }

    fn put(&self, bytes: &[u8]) -> Result<(), StoreError> {
        self.entry()?.set_secret(bytes).map_err(map_keyring)
    }

    fn remove(&self) -> Result<bool, StoreError> {
        match self.entry()?.delete_credential() {
            Ok(()) => Ok(true),
            Err(KeyringError::NoEntry) => Ok(false),
            Err(e) => Err(map_keyring(e)),
        }
    }
}

/// Opt-in, unencrypted, owner-only file store (Unix).
#[derive(Debug)]
pub struct FileStore {
    #[cfg_attr(not(unix), allow(dead_code))]
    path: PathBuf,
}

impl FileStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Default location: `$XDG_STATE_HOME/openlink/<slot file>` or
    /// `$HOME/.local/state/openlink/<slot file>`.
    pub fn default_path(slot: Slot) -> Option<PathBuf> {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
        Some(base.join("openlink").join(slot.file_name()))
    }
}

#[cfg(unix)]
impl RawStore for FileStore {
    fn get(&self) -> Result<Option<Vec<u8>>, StoreError> {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let mode = std::fs::metadata(&self.path)
                    .map_err(io)?
                    .permissions()
                    .mode();
                if mode & 0o077 != 0 {
                    return Err(StoreError::Unavailable(format!(
                        "the secret file is accessible to other users (mode {:o}); fix its permissions or run `openlink forget`",
                        mode & 0o777
                    )));
                }
                Ok(Some(bytes))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io(e)),
        }
    }

    fn put(&self, bytes: &[u8]) -> Result<(), StoreError> {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let dir = self
            .path
            .parent()
            .ok_or_else(|| StoreError::Io("no parent directory".into()))?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(io)?;
        // Write a sibling temp file with owner-only mode, then rename: never a partial or
        // world-readable secret.
        let tmp = self.path.with_extension("tmp");
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(io)?;
        f.write_all(bytes).and_then(|()| f.sync_all()).map_err(io)?;
        std::fs::rename(&tmp, &self.path).map_err(io)
    }

    fn remove(&self) -> Result<bool, StoreError> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(io(e)),
        }
    }
}

#[cfg(unix)]
fn io(e: std::io::Error) -> StoreError {
    StoreError::Io(e.kind().to_string())
}

/// In-memory store for tests and fakes.
#[derive(Debug, Default)]
pub struct MemoryStore {
    slot: Mutex<Option<Vec<u8>>>,
}

impl RawStore for MemoryStore {
    fn get(&self) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.slot.lock().expect("lock").clone())
    }
    fn put(&self, bytes: &[u8]) -> Result<(), StoreError> {
        *self.slot.lock().expect("lock") = Some(bytes.to_vec());
        Ok(())
    }
    fn remove(&self) -> Result<bool, StoreError> {
        Ok(self.slot.lock().expect("lock").take().is_some())
    }
}

impl MemoryStore {
    /// Test hook: place raw bytes (for corruption tests).
    pub fn put_raw(&self, bytes: Vec<u8>) {
        *self.slot.lock().expect("lock") = Some(bytes);
    }
}

/// Open the raw store for a slot: protected storage unless the operator
/// explicitly asked for the file fallback.
pub fn open_raw_store(slot: Slot) -> Result<Box<dyn RawStore>, StoreError> {
    match std::env::var("OPENLINK_STORE").as_deref() {
        Ok("file") => {
            let path = FileStore::default_path(slot).ok_or_else(|| {
                StoreError::Unavailable(
                    "cannot locate a state directory: set HOME or XDG_STATE_HOME".into(),
                )
            })?;
            Ok(Box::new(FileStore::new(path)))
        }
        Ok("") | Err(_) => Ok(Box::new(KeyringStore::with_account(slot.account()))),
        Ok(other) => Err(StoreError::Unavailable(format!(
            "OPENLINK_STORE={other} is not recognized; use `file` or leave it unset"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_lifecycle() {
        let s = MemoryStore::default();
        assert!(s.get().unwrap().is_none());
        s.put(&[1, 2, 3]).unwrap();
        assert_eq!(s.get().unwrap(), Some(vec![1, 2, 3]));
        assert!(s.remove().unwrap());
        assert!(!s.remove().unwrap());
        assert!(s.get().unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn file_store_is_owner_only_atomic_and_rejects_loose_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("openlink-test-{}", std::process::id()));
        let store = FileStore::new(dir.join("nested").join("identity"));
        assert!(store.get().unwrap().is_none());
        store.put(&[7; 40]).unwrap();
        assert_eq!(
            std::fs::metadata(&store.path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(store.path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(store.get().unwrap(), Some(vec![7; 40]));
        std::fs::set_permissions(&store.path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(store.get(), Err(StoreError::Unavailable(_))));
        assert!(store.remove().unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Exercises the real OS store. Ignored by default (CI runners may lack one);
/// run with `cargo test -p openlink-server -- --ignored os_store`.
#[cfg(test)]
mod os_store_tests {
    use super::*;

    #[test]
    #[ignore = "touches the real OS credential store"]
    fn os_store_round_trip() {
        let store = KeyringStore::with_account(format!("test-{}", std::process::id()));
        assert!(store.get().unwrap().is_none());
        store.put(&[9; 32]).unwrap();
        assert_eq!(store.get().unwrap(), Some(vec![9; 32]));
        assert!(store.remove().unwrap());
        assert!(!store.remove().unwrap());
        assert!(store.get().unwrap().is_none());
    }
}
