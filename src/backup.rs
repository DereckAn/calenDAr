//! Nightly copy of the database (#16): one dated file per day in BACKUP_DIR,
//! the last 14 kept. Restoring is copying one back (see ARCHITECTURE.md).

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::{Local, NaiveDate, NaiveTime};
use sqlx::SqlitePool;

const KEEP: usize = 14;
/// Backups are made from this hour on. A machine that was off then makes the
/// day's backup when it's back.
const FROM_HOUR: u32 = 3;

/// Where the backups of one database go.
#[derive(Debug, Clone)]
pub struct Backups {
    dir: PathBuf,
    /// The database's file name without ".db", so a test database never
    /// takes the real one's place.
    name: String,
}

impl Backups {
    /// In `dir`, or in "backups" next to the database when it's empty.
    pub fn new(pool: &SqlitePool, dir: &str) -> Self {
        let options = pool.connect_options();
        let db = options.get_filename();
        Self {
            dir: match dir.trim() {
                "" => db.with_file_name("backups"),
                d => d.into(),
            },
            name: db
                .file_stem()
                .map_or_else(|| "calendar".into(), |s| s.to_string_lossy().into_owned()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, date: NaiveDate) -> PathBuf {
        self.dir.join(format!("{}-{date}.db", self.name))
    }

    /// The date of one of this database's backups; None for any other file.
    fn date_of(&self, file: &str) -> Option<NaiveDate> {
        let date = file
            .strip_prefix(&self.name)?
            .strip_prefix('-')?
            .strip_suffix(".db")?;
        NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()
    }

    /// Writes `date`'s backup, then deletes all but the newest KEEP. The file
    /// gets its name only once it's complete.
    async fn write(&self, pool: &SqlitePool, date: NaiveDate) -> Result<(), String> {
        let io = |e: io::Error| format!("{}: {e}", self.dir.display());
        fs::create_dir_all(&self.dir).map_err(io)?;
        let path = self.path(date);
        let part = path.with_extension("part");
        // Left by a run that was cut off; VACUUM INTO wants a new file.
        match fs::remove_file(&part) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io(e)),
            _ => {}
        }
        sqlx::query("VACUUM INTO ?")
            .bind(part.to_string_lossy().into_owned())
            .execute(pool)
            .await
            .map_err(|e| e.to_string())?;
        fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .and_then(|f| f.sync_all())
            .map_err(io)?;
        fs::rename(&part, &path).map_err(io)?;
        self.prune().map_err(io)
    }

    fn prune(&self) -> io::Result<()> {
        let mut dates: Vec<NaiveDate> = fs::read_dir(&self.dir)?
            .filter_map(|f| self.date_of(&f.ok()?.file_name().to_string_lossy()))
            .collect();
        dates.sort();
        for date in dates.iter().rev().skip(KEEP) {
            fs::remove_file(self.path(*date))?;
        }
        Ok(())
    }
}

/// Makes each day's backup once, from FROM_HOUR on. A failed one is tried
/// again every 10 minutes.
pub fn spawn(pool: SqlitePool, backups: Backups) {
    let from = NaiveTime::from_hms_opt(FROM_HOUR, 0, 0).expect("a valid hour");
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(600));
        loop {
            every.tick().await;
            let local = Local::now();
            let date = local.date_naive();
            if local.time() < from || backups.path(date).exists() {
                continue;
            }
            match backups.write(&pool, date).await {
                Ok(()) => println!("backup: {}", backups.path(date).display()),
                Err(e) => eprintln!("backup failed: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks;

    #[tokio::test]
    async fn backs_up_prunes_and_restores() {
        let root = std::env::temp_dir().join(format!("calendar-backup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let open = async |path: PathBuf| {
            crate::connect(&format!("sqlite://{}", path.display()))
                .await
                .unwrap()
        };
        let day: NaiveDate = "2026-03-20".parse().unwrap();
        let pool = open(root.join("calendar.db")).await;
        tasks::create(&pool, "Keep me", "today", day, 0)
            .await
            .unwrap();

        let b = Backups::new(&pool, " ");
        assert_eq!(b.dir(), root.join("backups"));
        // Files that aren't this database's backups are never touched.
        fs::create_dir_all(b.dir()).unwrap();
        let others = [
            "test-77-2020-01-01.db",
            "calendar-old.db",
            "calendar-backup.db",
            "calendar-2020-01-01.db.txt",
        ];
        for f in others {
            fs::write(b.dir().join(f), "x").unwrap();
        }
        // A cut-off run left this.
        fs::write(b.dir().join("calendar-2026-03-20.part"), "junk").unwrap();

        // 16 days: the last 14 stay.
        for i in (0..16).rev() {
            b.write(&pool, day - chrono::Days::new(i)).await.unwrap();
        }
        let files = || -> Vec<String> {
            let mut f: Vec<String> = fs::read_dir(b.dir())
                .unwrap()
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .collect();
            f.sort();
            f
        };
        let ours: Vec<String> = files()
            .into_iter()
            .filter(|f| b.date_of(f).is_some())
            .collect();
        assert_eq!(ours.len(), KEEP);
        assert_eq!(ours[0], "calendar-2026-03-07.db");
        assert_eq!(ours[13], "calendar-2026-03-20.db");
        assert_eq!(files().len(), KEEP + others.len(), "nothing left behind");

        // On a fresh machine: copy the file into place and start.
        let fresh = root.join("fresh");
        fs::create_dir_all(&fresh).unwrap();
        fs::copy(b.path(day), fresh.join("calendar.db")).unwrap();
        let restored = open(fresh.join("calendar.db")).await;
        let task = tasks::get(&restored, 1).await.unwrap().unwrap();
        assert_eq!(task.title, "Keep me");
        tasks::create(&restored, "New", "today", day, 0)
            .await
            .unwrap();

        // A folder that can't be written says so.
        let bad = Backups::new(&pool, &root.join("calendar.db/x").to_string_lossy());
        assert!(bad.write(&pool, day).await.is_err());
        fs::remove_dir_all(&root).unwrap();
    }
}
