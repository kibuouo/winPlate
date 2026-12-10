use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use tokio::process::Command;
use tokio::sync::watch;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Returns current wall-clock Unix timestamp in milliseconds.
pub(crate) fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Formats a future reset timestamp as compact relative duration (`2d 3h`, `4h 35m`, `12m`).
pub(crate) fn format_reset_timestamp(reset_at_ms: i64, now_ms: i64) -> String {
    let delta_ms = (reset_at_ms - now_ms) as f64;
    let remaining_minutes = (delta_ms / 60_000.0).ceil().max(0.0) as u64;
    let days = remaining_minutes / 1440;
    let hours = (remaining_minutes % 1440) / 60;
    let minutes = remaining_minutes % 60;

    if days > 0 {
        if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if minutes > 0 {
            format!("{hours}h {minutes}m")
        } else {
            format!("{hours}h")
        }
    } else {
        format!("{minutes}m")
    }
}

/// Formats a timestamp in milliseconds as local 24-hour `HH:MM`.
pub(crate) fn format_reset_clock(reset_at_ms: i64) -> Option<String> {
    Local
        .timestamp_millis_opt(reset_at_ms)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
}

/// Parses an ISO-8601 timestamp (RFC3339 or local naive datetime) into Unix milliseconds.
pub(crate) fn parse_iso_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp_millis());
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            if let Some(local) = Local.from_local_datetime(&naive).earliest() {
                return Some(local.timestamp_millis());
            }
            return Some(naive.and_utc().timestamp_millis());
        }
    }
    None
}

/// Case-insensitive lookup in an environment variable slice.
pub(crate) fn env_value<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Returns the user home directory from platform environment variables.
pub(crate) fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let drive = std::env::var_os("HOMEDRIVE")?;
                let path = std::env::var_os("HOMEPATH")?;
                let mut combined = PathBuf::from(drive);
                combined.push(path);
                Some(combined)
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Searches a delimited `PATH` string for any candidate executable name that exists as a file.
pub(crate) fn find_executable_on_path<F>(
    path_value: &str,
    names: &[&str],
    delimiter: char,
    is_file: F,
) -> Option<PathBuf>
where
    F: Fn(&Path) -> bool,
{
    for directory in path_value
        .split(delimiter)
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
    {
        let dir_path = Path::new(directory);
        for name in names {
            let candidate = dir_path.join(name);
            if is_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Applies `CREATE_NO_WINDOW` on Windows so GUI builds never flash console windows.
pub(crate) fn configure_background_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Builds a `tokio::process::Command` that safely runs `.cmd`/`.bat` shims on Windows too.
pub(crate) fn build_cli_command(executable: &Path, args: &[&str]) -> Command {
    #[cfg(windows)]
    {
        let is_batch = executable
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
        if is_batch {
            let mut cmd = Command::new("cmd.exe");
            cmd.arg("/d").arg("/s").arg("/c").arg(executable).args(args);
            configure_background_command(&mut cmd);
            return cmd;
        }
    }
    let mut cmd = Command::new(executable);
    cmd.args(args);
    configure_background_command(&mut cmd);
    cmd
}

type FlightOutcome<T> = Option<Result<T, ()>>;
type ActiveFlight<T> = Option<(u64, watch::Receiver<FlightOutcome<T>>)>;

/// Cancel-safe single-flight async deduplicator using `tokio::sync::watch`.
pub(crate) struct SingleFlight<T> {
    next_id: AtomicU64,
    current: Mutex<ActiveFlight<T>>,
}

impl<T> Default for SingleFlight<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SingleFlight<T> {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            current: Mutex::new(None),
        }
    }
}

impl<T: Clone + Send + Sync + 'static> SingleFlight<T> {
    pub(crate) async fn run<F, Fut>(&self, work: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        enum Role<T> {
            Leader(u64, watch::Sender<FlightOutcome<T>>),
            Follower(watch::Receiver<FlightOutcome<T>>),
        }

        let mut work_opt = Some(work);
        loop {
            let role = {
                let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((_, rx)) = guard.as_ref() {
                    Role::Follower(rx.clone())
                } else {
                    let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                    let (tx, rx) = watch::channel(None);
                    *guard = Some((id, rx));
                    Role::Leader(id, tx)
                }
            };

            match role {
                Role::Follower(mut rx) => {
                    if let Ok(Some(Ok(value))) =
                        rx.wait_for(|v| v.is_some()).await.map(|r| r.clone())
                    {
                        return value;
                    }
                    // Leader dropped or cancelled; retry loop.
                }
                Role::Leader(id, tx) => {
                    struct LeaderGuard<'a, T> {
                        id: u64,
                        current: &'a Mutex<ActiveFlight<T>>,
                        tx: Option<watch::Sender<FlightOutcome<T>>>,
                    }
                    impl<T> Drop for LeaderGuard<'_, T> {
                        fn drop(&mut self) {
                            if let Some(tx) = self.tx.take() {
                                let mut guard =
                                    self.current.lock().unwrap_or_else(|e| e.into_inner());
                                if guard.as_ref().is_some_and(|(cur_id, _)| *cur_id == self.id) {
                                    *guard = None;
                                }
                                let _ = tx.send(Some(Err(())));
                            }
                        }
                    }

                    let mut leader_guard = LeaderGuard {
                        id,
                        current: &self.current,
                        tx: Some(tx),
                    };

                    let work_fn = work_opt.take().expect("leader only runs once");
                    let value = work_fn().await;

                    {
                        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.as_ref().is_some_and(|(cur_id, _)| *cur_id == id) {
                            *guard = None;
                        }
                    }
                    if let Some(tx) = leader_guard.tx.take() {
                        let _ = tx.send(Some(Ok(value.clone())));
                    }
                    return value;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    use std::sync::Arc;
    use std::time::Duration;

    #[tokio::test]
    async fn single_flight_coalesces_concurrent_callers_and_recovers_on_cancel() {
        let flight = Arc::new(SingleFlight::<u32>::new());
        let calls = Arc::new(AtomicUsize::new(0));
        let (gate_tx, mut gate_rx) = tokio::sync::watch::channel(false);

        let f1 = {
            let flight = Arc::clone(&flight);
            let calls = Arc::clone(&calls);
            tokio::spawn(async move {
                flight
                    .run(|| async move {
                        calls.fetch_add(1, AtomicOrdering::SeqCst);
                        let _ = gate_rx.wait_for(|v| *v).await;
                        42
                    })
                    .await
            })
        };

        // Give task 1 a moment to become leader
        tokio::time::sleep(Duration::from_millis(20)).await;

        let f2 = {
            let flight = Arc::clone(&flight);
            let calls = Arc::clone(&calls);
            tokio::spawn(async move {
                flight
                    .run(|| async move {
                        calls.fetch_add(1, AtomicOrdering::SeqCst);
                        99
                    })
                    .await
            })
        };

        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = gate_tx.send(true);
        assert_eq!(f1.await.unwrap(), 42);
        assert_eq!(f2.await.unwrap(), 42);
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);

        // Verify cancel recovery: aborting a leader lets the follower become leader cleanly
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let f3 = {
            let flight = Arc::clone(&flight);
            tokio::spawn(async move {
                flight
                    .run(|| async move {
                        let _ = started_tx.send(());
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        1
                    })
                    .await
            })
        };
        started_rx.await.unwrap();
        let f4 = {
            let flight = Arc::clone(&flight);
            tokio::spawn(async move { flight.run(|| async { 77 }).await })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        f3.abort();
        let _ = f3.await;
        assert_eq!(f4.await.unwrap(), 77);
    }
}
