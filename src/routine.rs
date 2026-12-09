//! Weekly routine blocks (#36): a template of fixed blocks on chosen
//! weekdays. Today's blocks are computed from it, not stored per day.
//! Edited from the phone in #37, drawn on the TV in #38.

use chrono::{NaiveDate, NaiveTime, Weekday};
use sqlx::SqlitePool;

use crate::calendar::local_to_utc;

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Block {
    pub id: i64,
    pub name: String,
    pub color: String,
    /// "mon,tue,wed"
    pub weekdays: String,
    /// Local "HH:MM".
    pub start_time: String,
    pub duration_min: i64,
    pub project_id: Option<i64>,
    pub topic_id: Option<i64>,
    pub active: bool,
    /// The linked project's name, if any.
    pub project: Option<String>,
}

/// Every day code, Monday first, as stored in `weekdays`.
pub const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// "mon" … "sun", as stored in `weekdays`.
pub fn day_code(d: Weekday) -> &'static str {
    match d {
        Weekday::Mon => "mon",
        Weekday::Tue => "tue",
        Weekday::Wed => "wed",
        Weekday::Thu => "thu",
        Weekday::Fri => "fri",
        Weekday::Sat => "sat",
        Weekday::Sun => "sun",
    }
}

impl Block {
    /// Start and end on `date`, Unix seconds.
    // ponytail: the TV reads this from #38.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn times_on(&self, date: NaiveDate) -> Option<(i64, i64)> {
        let t = NaiveTime::parse_from_str(&self.start_time, "%H:%M").ok()?;
        let start = local_to_utc(date.and_time(t)).timestamp();
        Some((start, start + self.duration_min * 60))
    }
}

const SELECT: &str = "SELECT b.id, b.name, b.color, b.weekdays, b.start_time, b.duration_min,
        b.project_id, b.topic_id, b.active, p.name AS project
        FROM routine_blocks b LEFT JOIN projects p ON p.id = b.project_id";

/// Active blocks that repeat on `day`, by start time.
// ponytail: the TV reads this from #38.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn for_weekday(pool: &SqlitePool, day: Weekday) -> sqlx::Result<Vec<Block>> {
    sqlx::query_as::<_, Block>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE b.active = 1 AND instr(',' || b.weekdays || ',', ',' || ? || ',') > 0
         ORDER BY b.start_time, b.id"
    )))
    .bind(day_code(day))
    .fetch_all(pool)
    .await
}

/// What the edit form sets. `weekdays` and `start_time` are also checked by
/// the database.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub name: String,
    pub color: String,
    pub weekdays: String,
    pub start_time: String,
    pub duration_min: i64,
    pub project_id: Option<i64>,
    pub active: bool,
}

/// Every block, active or not, by start time.
pub async fn all(pool: &SqlitePool) -> sqlx::Result<Vec<Block>> {
    sqlx::query_as::<_, Block>(sqlx::AssertSqlSafe(format!(
        "{SELECT} ORDER BY b.start_time, b.id"
    )))
    .fetch_all(pool)
    .await
}

pub async fn get(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<Block>> {
    sqlx::query_as::<_, Block>(sqlx::AssertSqlSafe(format!("{SELECT} WHERE b.id = ?")))
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn create(pool: &SqlitePool, e: &Edit, now: i64) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO routine_blocks
            (name, color, weekdays, start_time, duration_min, project_id, active, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(&e.name)
    .bind(&e.color)
    .bind(&e.weekdays)
    .bind(&e.start_time)
    .bind(e.duration_min)
    .bind(e.project_id)
    .bind(e.active)
    .bind(now)
    .fetch_one(pool)
    .await
}

/// False when there is no such block.
pub async fn update(pool: &SqlitePool, id: i64, e: &Edit) -> sqlx::Result<bool> {
    let r = sqlx::query(
        "UPDATE routine_blocks SET name = ?, color = ?, weekdays = ?, start_time = ?,
            duration_min = ?, project_id = ?, active = ?
         WHERE id = ?",
    )
    .bind(&e.name)
    .bind(&e.color)
    .bind(&e.weekdays)
    .bind(&e.start_time)
    .bind(e.duration_min)
    .bind(e.project_id)
    .bind(e.active)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Deletes the block and its time entries; its notes stay.
pub async fn delete(pool: &SqlitePool, id: i64) -> sqlx::Result<bool> {
    let r = sqlx::query("DELETE FROM routine_blocks WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Projects a block can link to: the ones not done, by name.
pub async fn projects(pool: &SqlitePool) -> sqlx::Result<Vec<(i64, String)>> {
    sqlx::query_as(
        "SELECT id, name FROM projects WHERE status != 'done' ORDER BY name COLLATE NOCASE",
    )
    .fetch_all(pool)
    .await
}

/// The example routine from #37, on weekdays. Times are a starting point
/// to change. "Rust" gets its study topic once topics exist (#26).
pub const EXAMPLE: [(&str, &str, i64); 6] = [
    ("Reading", "06:30", 60),
    ("Gym", "07:30", 90),
    ("Projects", "09:00", 180),
    ("Rust", "18:00", 60),
    ("Piano", "19:15", 60),
    ("Games", "21:00", 60),
];

/// Adds the example routine, only while there are no blocks at all.
/// Returns whether it added anything.
pub async fn add_example(pool: &SqlitePool, now: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM routine_blocks")
        .fetch_one(&mut *tx)
        .await?;
    if count > 0 {
        return Ok(false);
    }
    for (name, start, minutes) in EXAMPLE {
        sqlx::query(
            "INSERT INTO routine_blocks (name, weekdays, start_time, duration_min, created_at)
             VALUES (?, 'mon,tue,wed,thu,fri', ?, ?, ?)",
        )
        .bind(name)
        .bind(start)
        .bind(minutes)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Minutes after midnight for "HH:MM".
fn minutes(hhmm: &str) -> Option<i64> {
    let t = NaiveTime::parse_from_str(hhmm, "%H:%M").ok()?;
    Some(chrono::Timelike::num_seconds_from_midnight(&t) as i64 / 60)
}

fn title_day(code: &str) -> String {
    let mut c = code.chars();
    c.next()
        .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
        .unwrap_or_default()
}

impl Block {
    pub fn on(&self, day: &str) -> bool {
        self.weekdays.split(',').any(|d| d == day)
    }

    /// "Daily", "Weekdays", "Weekends", or "Mon Wed Fri".
    pub fn days_label(&self) -> String {
        let on: Vec<&str> = DAYS.iter().copied().filter(|d| self.on(d)).collect();
        match on.as_slice() {
            [_, _, _, _, _, _, _] => "Daily".into(),
            ["mon", "tue", "wed", "thu", "fri"] => "Weekdays".into(),
            ["sat", "sun"] => "Weekends".into(),
            days => days
                .iter()
                .map(|d| title_day(d))
                .collect::<Vec<_>>()
                .join(" "),
        }
    }

    /// Local end time, "08:30"; "+1" when it ends after midnight.
    pub fn end_time(&self) -> String {
        let Some(start) = minutes(&self.start_time) else {
            return String::new();
        };
        let end = start + self.duration_min;
        let next = if end > 24 * 60 { " +1" } else { "" };
        format!("{:02}:{:02}{next}", end / 60 % 24, end % 60)
    }

    /// "1 h 30 min".
    pub fn length(&self) -> String {
        match (self.duration_min / 60, self.duration_min % 60) {
            (0, m) => format!("{m} min"),
            (h, 0) => format!("{h} h"),
            (h, m) => format!("{h} h {m} min"),
        }
    }
}

/// Active blocks that run at the same time, as "Gym and Reading overlap
/// on Mon, Wed". A block that runs past midnight counts on the next day.
pub fn overlaps(blocks: &[Block]) -> Vec<String> {
    const DAY: i64 = 24 * 60;
    const WEEK: i64 = 7 * DAY;
    // Each repeat of a block as [start, end) minutes from Monday 00:00.
    let spans = |b: &Block| -> Vec<(i64, i64)> {
        let Some(start) = minutes(&b.start_time) else {
            return Vec::new();
        };
        (0..7)
            .filter(|&i| b.on(DAYS[i]))
            .map(|i| {
                let s = i as i64 * DAY + start;
                (s, s + b.duration_min)
            })
            .collect()
    };
    let active: Vec<&Block> = blocks.iter().filter(|b| b.active).collect();
    let mut out = Vec::new();
    for (i, a) in active.iter().enumerate() {
        for b in &active[i + 1..] {
            let mut days = Vec::new();
            for (sa, ea) in spans(a) {
                for (sb, eb) in spans(b) {
                    // Sunday night runs into Monday morning.
                    for shift in [-WEEK, 0, WEEK] {
                        let (sb, eb) = (sb + shift, eb + shift);
                        if sa < eb && sb < ea {
                            let day = (sa.max(sb).rem_euclid(WEEK) / DAY) as usize;
                            if !days.contains(&day) {
                                days.push(day);
                            }
                        }
                    }
                }
            }
            if !days.is_empty() {
                days.sort_unstable();
                let days: Vec<String> = days.iter().map(|&d| title_day(DAYS[d])).collect();
                out.push(format!(
                    "{} and {} overlap on {}",
                    a.name,
                    b.name,
                    days.join(", ")
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::local_midnight;

    async fn pool() -> SqlitePool {
        crate::connect("sqlite::memory:").await.unwrap()
    }

    fn edit(name: &str, weekdays: &str, start_time: &str, duration_min: i64) -> Edit {
        Edit {
            name: name.into(),
            color: "#ffb000".into(),
            weekdays: weekdays.into(),
            start_time: start_time.into(),
            duration_min,
            project_id: None,
            active: true,
        }
    }

    async fn create(
        pool: &SqlitePool,
        name: &str,
        weekdays: &str,
        start_time: &str,
        duration_min: i64,
        now: i64,
    ) -> sqlx::Result<i64> {
        super::create(pool, &edit(name, weekdays, start_time, duration_min), now).await
    }

    async fn exec(pool: &SqlitePool, sql: &str) -> sqlx::Result<()> {
        // Test fixtures only: fixed SQL written here.
        sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
            .execute(pool)
            .await
            .map(|_| ())
    }

    #[tokio::test]
    async fn blocks_for_a_weekday() {
        let pool = pool().await;
        create(&pool, "Gym", "mon,wed,fri", "07:00", 60, 0)
            .await
            .unwrap();
        create(&pool, "Rust", "mon,tue,wed,thu,fri", "20:00", 45, 0)
            .await
            .unwrap();
        create(&pool, "Piano", "tue,thu", "19:00", 30, 0)
            .await
            .unwrap();
        create(&pool, "Reading", "mon", "06:30", 20, 0)
            .await
            .unwrap();
        let games = create(&pool, "Games", "mon,sat", "21:00", 60, 0)
            .await
            .unwrap();
        exec(
            &pool,
            &format!("UPDATE routine_blocks SET active = 0 WHERE id = {games}"),
        )
        .await
        .unwrap();

        let names = |blocks: Vec<Block>| blocks.into_iter().map(|b| b.name).collect::<Vec<_>>();
        assert_eq!(
            names(for_weekday(&pool, Weekday::Mon).await.unwrap()),
            ["Reading", "Gym", "Rust"],
            "by start time; inactive left out"
        );
        assert_eq!(
            names(for_weekday(&pool, Weekday::Thu).await.unwrap()),
            ["Piano", "Rust"]
        );
        assert!(for_weekday(&pool, Weekday::Sun).await.unwrap().is_empty());
        assert!(
            for_weekday(&pool, Weekday::Sat).await.unwrap().is_empty(),
            "only the inactive block"
        );
    }

    fn block(name: &str, weekdays: &str, start_time: &str, duration_min: i64) -> Block {
        let e = edit(name, weekdays, start_time, duration_min);
        Block {
            id: 0,
            name: e.name,
            color: e.color,
            weekdays: e.weekdays,
            start_time: e.start_time,
            duration_min,
            project_id: None,
            topic_id: None,
            active: true,
            project: None,
        }
    }

    #[test]
    fn labels() {
        let b = block("Gym", "mon,tue,wed,thu,fri", "07:30", 90);
        assert_eq!(
            (b.days_label(), b.end_time(), b.length()),
            ("Weekdays".into(), "09:00".into(), "1 h 30 min".into())
        );
        assert_eq!(block("x", "sat,sun", "23:00", 120).end_time(), "01:00 +1");
        assert_eq!(block("x", "sat,sun", "23:00", 60).end_time(), "00:00");
        assert_eq!(block("x", "sat,sun", "09:00", 45).days_label(), "Weekends");
        assert_eq!(
            block("x", &DAYS.join(","), "09:00", 45).days_label(),
            "Daily"
        );
        assert_eq!(
            block("x", "mon,wed,sun", "09:00", 5).days_label(),
            "Mon Wed Sun"
        );
    }

    #[test]
    fn overlap_warnings() {
        let mut paused = block("Paused", "mon", "07:00", 600);
        paused.active = false;
        let blocks = [
            block("Gym", "mon,wed,fri", "07:00", 90),
            block("Reading", "mon,tue,wed", "08:00", 30),
            block("Piano", "mon", "08:30", 30), // starts as Gym ends
            block("Games", "sun", "23:30", 60), // into Monday 00:30
            block("Night", "mon", "00:00", 15),
            paused,
        ];
        assert_eq!(
            overlaps(&blocks),
            [
                "Gym and Reading overlap on Mon, Wed",
                "Games and Night overlap on Mon",
            ]
        );
        assert!(overlaps(&blocks[..1]).is_empty());
    }

    #[tokio::test]
    async fn edit_and_example() {
        let pool = pool().await;
        assert!(add_example(&pool, 0).await.unwrap());
        assert!(!add_example(&pool, 0).await.unwrap(), "only when empty");
        let blocks = all(&pool).await.unwrap();
        assert_eq!(blocks.len(), EXAMPLE.len());
        assert!(overlaps(&blocks).is_empty(), "the example fits together");
        assert!(for_weekday(&pool, Weekday::Sat).await.unwrap().is_empty());

        exec(
            &pool,
            "INSERT INTO projects (name, created_at) VALUES ('calenDAr', 0)",
        )
        .await
        .unwrap();
        assert_eq!(projects(&pool).await.unwrap(), [(1, "calenDAr".into())]);
        let id = blocks.iter().find(|b| b.name == "Projects").unwrap().id;
        let e = Edit {
            project_id: Some(1),
            active: false,
            color: "#00aaff".into(),
            ..edit("calenDAr", "sat", "10:00", 120)
        };
        assert!(update(&pool, id, &e).await.unwrap());
        let b = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(
            (
                b.name.as_str(),
                b.project.as_deref(),
                b.active,
                b.weekdays.as_str()
            ),
            ("calenDAr", Some("calenDAr"), false, "sat")
        );
        assert!(
            for_weekday(&pool, Weekday::Sat).await.unwrap().is_empty(),
            "paused"
        );
        assert!(!update(&pool, 99, &e).await.unwrap());

        assert!(delete(&pool, id).await.unwrap());
        assert!(!delete(&pool, id).await.unwrap());
        assert_eq!(all(&pool).await.unwrap().len(), EXAMPLE.len() - 1);
    }

    #[tokio::test]
    async fn times_on_a_date() {
        let pool = pool().await;
        create(&pool, "Gym", "tue", "07:30", 90, 0).await.unwrap();
        let b = &for_weekday(&pool, Weekday::Tue).await.unwrap()[0];
        let date: NaiveDate = "2026-03-10".parse().unwrap();
        let midnight = local_midnight(date).timestamp();
        assert_eq!(
            b.times_on(date),
            Some((midnight + 450 * 60, midnight + 540 * 60))
        );
    }

    #[tokio::test]
    async fn database_rules() {
        let pool = pool().await;
        let bad = [
            ("", "07:00", 30),
            ("monday", "07:00", 30),
            ("mon,funday", "07:00", 30),
            ("Mon", "07:00", 30),
            ("mon", "7:00", 30),
            ("mon", "24:00", 30),
            ("mon", "07:60", 30),
            ("mon", "07:00", 0),
        ];
        for (days, start, dur) in bad {
            assert!(
                create(&pool, "x", days, start, dur, 0).await.is_err(),
                "{days:?} {start:?} {dur} should fail"
            );
        }
        let id = create(&pool, "Projects", "mon,sun", "23:59", 1, 0)
            .await
            .unwrap();

        // A block links to a project or a topic, not both.
        exec(
            &pool,
            "INSERT INTO projects (name, created_at) VALUES ('calenDAr', 0)",
        )
        .await
        .unwrap();
        exec(
            &pool,
            &format!("UPDATE routine_blocks SET project_id = 1 WHERE id = {id}"),
        )
        .await
        .unwrap();
        assert!(
            exec(
                &pool,
                &format!("UPDATE routine_blocks SET topic_id = 1 WHERE id = {id}")
            )
            .await
            .is_err()
        );

        // A time entry belongs to a task or a block, exactly one.
        exec(
            &pool,
            "INSERT INTO tasks (title, horizon, horizon_date, created_at)
             VALUES ('t', 'today', '2026-03-10', 0)",
        )
        .await
        .unwrap();
        let entry = |task: &str, block: &str, ended: &str| {
            format!(
                "INSERT INTO time_entries (task_id, block_id, started_at, ended_at)
                 VALUES ({task}, {block}, 100, {ended})"
            )
        };
        exec(&pool, &entry("1", "NULL", "200")).await.unwrap();
        exec(&pool, &entry("NULL", &id.to_string(), "NULL"))
            .await
            .unwrap();
        assert!(exec(&pool, &entry("NULL", "NULL", "200")).await.is_err());
        assert!(
            exec(&pool, &entry("1", &id.to_string(), "200"))
                .await
                .is_err()
        );
        assert!(
            exec(&pool, &entry("1", "NULL", "NULL")).await.is_err(),
            "one running entry, task or block"
        );

        // Notes need text; a review's stats are JSON, one per day.
        let note = |text: &str| {
            format!(
                "INSERT INTO daily_notes (date, block_id, text, created_at)
                 VALUES ('2026-03-10', {id}, '{text}', 0)"
            )
        };
        exec(&pool, &note("Read chapter 4")).await.unwrap();
        assert!(exec(&pool, &note("")).await.is_err());
        let review = |stats: &str| {
            format!(
                "INSERT INTO daily_reviews (date, stats_json, summary_text, generated_at)
                 VALUES ('2026-03-10', '{stats}', 'Good day', 0)"
            )
        };
        assert!(exec(&pool, &review("not json")).await.is_err());
        exec(&pool, &review(r#"{"blocks": 3}"#)).await.unwrap();
        assert!(exec(&pool, &review("{}")).await.is_err(), "one per day");

        // Deleting a block deletes its time entries and keeps its notes.
        exec(
            &pool,
            &format!("DELETE FROM routine_blocks WHERE id = {id}"),
        )
        .await
        .unwrap();
        let count = |sql: &str| {
            let pool = pool.clone();
            let sql = sql.to_string();
            async move {
                sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            count("SELECT count(*) FROM time_entries WHERE block_id IS NOT NULL").await,
            0
        );
        assert_eq!(
            count("SELECT count(*) FROM daily_notes WHERE block_id IS NULL").await,
            1
        );
    }
}
