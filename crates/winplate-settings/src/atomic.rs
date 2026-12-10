use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::error::SettingsError;

static WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

fn path_locks() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Serialize concurrent file read-modify-write operations targeting the same path.
pub(crate) fn serialize_path_write<T>(
    target: &Path,
    operation: impl FnOnce() -> Result<T, SettingsError>,
) -> Result<T, SettingsError> {
    let key = target.to_path_buf();
    let lock = {
        let mut map = path_locks()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(key)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    };
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    operation()
}

/// Write `contents` to `target` atomically via a unique temporary file in the same directory.
///
/// Always cleans up the temporary file if any step fails before rename succeeds.
pub(crate) fn atomic_write_bytes(
    target: &Path,
    contents: &[u8],
    context: &'static str,
) -> Result<(), SettingsError> {
    let parent = target.parent().ok_or_else(|| SettingsError::Io {
        context,
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path has no parent directory",
        ),
    })?;
    fs::create_dir_all(parent).map_err(|source| SettingsError::Io { context, source })?;

    let seq = WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings");
    let temp_path = parent.join(format!("{file_name}.{}.{}.tmp", std::process::id(), seq));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&temp_path)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, target)?;
        Ok(())
    })();

    if let Err(source) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(SettingsError::Io { context, source });
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

    pub struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        pub fn new(prefix: &str) -> Self {
            let id = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("winplate-{prefix}-{}-{id}", std::process::id()));
            fs::create_dir_all(&path).expect("failed to create temp dir for unit test");
            Self { path }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}
