//! Weekly routine blocks (#36): a template of fixed blocks on chosen
//! weekdays. Today's blocks are computed from it, not stored per day.
//! Edited from the phone in #37, drawn on the TV in #38.

// ponytail: nothing outside the tests reads blocks until #37 / #38.
#![cfg_attr(not(test), allow(dead_code))]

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
}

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
    pub fn times_on(&self, date: NaiveDate) -> Option<(i64, i64)> {
        let t = NaiveTime::parse_from_str(&self.start_time, "%H:%M").ok()?;
        let start = local_to_utc(date.and_time(t)).timestamp();
        Some((start, start + self.duration_min * 60))
    }
}

const SELECT: &str = "SELECT id, name, color, weekdays, start_time, duration_min, project_id,
        topic_id, active FROM routine_blocks";

/// Active blocks that repeat on `day`, by start time.
pub async fn for_weekday(pool: &SqlitePool, day: Weekday) -> sqlx::Result<Vec<Block>> {
    sqlx::query_as::<_, Block>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE active = 1 AND instr(',' || weekdays || ',', ',' || ? || ',') > 0
         ORDER BY start_time, id"
    )))
    .bind(day_code(day))
    .fetch_all(pool)
    .await
}

/// A new block. `weekdays` and `start_time` are checked by the database.
pub async fn create(
    pool: &SqlitePool,
    name: &str,
    weekdays: &str,
    start_time: &str,
    duration_min: i64,
    now: i64,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO routine_blocks (name, weekdays, start_time, duration_min, created_at)
         VALUES (?, ?, ?, ?, ?) RETURNING id",
    )
    .bind(name)
    .bind(weekdays)
    .bind(start_time)
    .bind(duration_min)
    .bind(now)
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::local_midnight;

    async fn pool() -> SqlitePool {
        crate::connect("sqlite::memory:").await.unwrap()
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
