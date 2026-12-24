//! Pausing: nothing goes up and nothing changes in the folder until the user
//! resumes, or until the pause ends by itself. Files still open and download.
//!
//! The pause is kept in the store under the key the Linux client uses, so a
//! restart does not undo it.

use std::sync::atomic::{AtomicI64, Ordering};

use pdfs_store::db::Db;
use tracing::warn;

const PAUSED_UNTIL_KEY: &str = "sync_paused_until";
/// A pause with no end: it lasts until the user resumes.
const FOREVER: i64 = i64::MAX;

/// The Unix second the pause ends, [`FOREVER`], or 0 for none.
pub struct Pause(AtomicI64);

impl Pause {
    /// The pause kept from an earlier run. A store that cannot be read counts
    /// as none, so it cannot hold changes back for good.
    pub fn load(db: &Db) -> Pause {
        let until = db.state_i64(PAUSED_UNTIL_KEY).unwrap_or_else(|error| {
            warn!(%error, "the pause could not be read; changes go up");
            None
        });
        Pause(AtomicI64::new(until.unwrap_or(0)))
    }

    /// Pause until Unix second `until` (`None`: until resumed), or resume.
    /// Kept in the store first, so a pause the user sees outlives a restart.
    pub fn set(&self, db: &Db, paused: bool, until: Option<i64>, now: i64) -> Result<(), String> {
        let value = match (paused, until) {
            (false, _) => 0,
            (true, None) => FOREVER,
            (true, Some(until)) if until <= now => {
                return Err("the pause would already be over".into());
            }
            (true, Some(until)) => until,
        };
        let kept = match value {
            0 => db.clear_state(PAUSED_UNTIL_KEY),
            value => db.set_state_i64(PAUSED_UNTIL_KEY, value),
        };
        kept.map_err(|error| format!("the pause could not be saved: {error}"))?;
        self.0.store(value, Ordering::Release);
        Ok(())
    }

    /// Whether changes are held back at `now`.
    pub fn holds(&self, now: i64) -> bool {
        now < self.0.load(Ordering::Acquire)
    }

    /// When the pause ends, for one that ends by itself.
    pub fn until(&self) -> Option<i64> {
        match self.0.load(Ordering::Acquire) {
            0 | FOREVER => None,
            until => Some(until),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (std::path::PathBuf, Db) {
        static N: AtomicI64 = AtomicI64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("pdfs-pause-{}-{n}.db", std::process::id()));
        let db = Db::open(&path).unwrap();
        (path, db)
    }

    #[test]
    fn a_pause_outlives_a_restart_and_ends_when_resumed() {
        let (path, db) = store();
        let pause = Pause::load(&db);
        assert!(!pause.holds(100));
        pause.set(&db, true, None, 100).unwrap();
        assert!(pause.holds(100) && pause.until().is_none());
        let again = Pause::load(&db);
        assert!(again.holds(i64::MAX - 1));
        again.set(&db, false, None, 100).unwrap();
        assert!(!again.holds(100));
        assert!(!Pause::load(&db).holds(100));
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_timed_pause_ends_by_itself() {
        let (path, db) = store();
        let pause = Pause::load(&db);
        pause.set(&db, true, Some(200), 100).unwrap();
        assert!(pause.holds(199));
        assert_eq!(pause.until(), Some(200));
        assert!(!pause.holds(200));
        assert!(pause.set(&db, true, Some(50), 100).is_err());
        drop(db);
        let _ = std::fs::remove_file(path);
    }
}
