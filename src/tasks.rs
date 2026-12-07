//! Tasks and projects (#21). Creating and editing them comes with the admin pages (#23).

use chrono::{Days, NaiveDate};
use sqlx::SqlitePool;

use crate::calendar::local_midnight;

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Task {
    pub id: i64,
    pub project_id: Option<i64>,
    pub title: String,
    pub due_date: Option<String>,
    pub scheduled_start: Option<i64>,
    pub duration_min: Option<i64>,
    pub horizon: String,
    pub horizon_date: Option<String>,
    pub status: String,
    pub done_at: Option<i64>,
}

impl Task {
    /// Not done, and its deadline or its "today" day is before `date`.
    pub fn is_overdue(&self, date: NaiveDate) -> bool {
        let day = date.format("%Y-%m-%d").to_string();
        let before = |d: &Option<String>| d.as_deref().is_some_and(|d| d < day.as_str());
        self.status != "done"
            && (before(&self.due_date) || (self.horizon == "today" && before(&self.horizon_date)))
    }
}

/// Everything that belongs on `date`:
/// - open tasks planned for that day, or for an earlier day and not done (carried over),
/// - open tasks due that day or earlier,
/// - tasks scheduled within that day (appointments included), done or not,
/// - tasks finished that day, so the TV can show them ticked off.
///
/// Scheduled ones first, by time; then by deadline and id.
pub async fn today(pool: &SqlitePool, date: NaiveDate) -> sqlx::Result<Vec<Task>> {
    let day = date.format("%Y-%m-%d").to_string();
    let start = local_midnight(date).timestamp();
    let end = local_midnight(date + Days::new(1)).timestamp();
    sqlx::query_as::<_, Task>(
        "SELECT id, project_id, title, due_date, scheduled_start, duration_min,
                horizon, horizon_date, status, done_at
         FROM tasks
         WHERE (status != 'done' AND horizon = 'today' AND horizon_date <= ?1)
            OR (status != 'done' AND due_date <= ?1)
            OR (scheduled_start >= ?2 AND scheduled_start < ?3)
            OR (done_at >= ?2 AND done_at < ?3)
         ORDER BY scheduled_start IS NULL, scheduled_start, due_date IS NULL, due_date, id",
    )
    .bind(&day)
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: &str = "2026-03-10";

    fn date(s: &str) -> NaiveDate {
        s.parse().unwrap()
    }

    /// Unix seconds for local `hh:mm` on `d`.
    fn at(d: &str, hh: i64, mm: i64) -> i64 {
        local_midnight(date(d)).timestamp() + hh * 3600 + mm * 60
    }

    async fn pool() -> SqlitePool {
        crate::connect("sqlite::memory:").await.unwrap()
    }

    async fn insert(pool: &SqlitePool, sql_values: &str) -> sqlx::Result<()> {
        // Test fixtures only: fixed values written here, nothing from outside.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO tasks (title, horizon, horizon_date, due_date, scheduled_start, status, done_at, created_at)
             VALUES {sql_values}"
        )))
        .execute(pool)
        .await
        .map(|_| ())
    }

    #[tokio::test]
    async fn today_picks_the_right_tasks() {
        let pool = pool().await;
        let dentist = at(DAY, 16, 0);
        let gym = at(DAY, 7, 30);
        let done_today = at(DAY, 11, 0);
        let yesterday_done = at("2026-03-09", 20, 0);
        let tomorrow = at("2026-03-11", 9, 0);
        insert(
            &pool,
            &format!(
                "('Plan today', 'today', '{DAY}', NULL, NULL, 'todo', NULL, 0),
             ('Carried over', 'today', '2026-03-08', NULL, NULL, 'todo', NULL, 0),
             ('Due today (week task)', 'week', '2026-03-09', '{DAY}', NULL, 'todo', NULL, 0),
             ('Overdue deadline', 'month', '2026-03-01', '2026-03-05', NULL, 'todo', NULL, 0),
             ('Dentist', 'today', '{DAY}', NULL, {dentist}, 'todo', NULL, 0),
             ('Gym', 'today', '{DAY}', NULL, {gym}, 'done', {done_today}, 0),
             ('Finished today', 'week', '2026-03-09', NULL, NULL, 'done', {done_today}, 0),
             ('Finished yesterday', 'today', '2026-03-09', NULL, NULL, 'done', {yesterday_done}, 0),
             ('Tomorrow', 'today', '2026-03-11', NULL, {tomorrow}, 'todo', NULL, 0),
             ('This week, no deadline', 'week', '2026-03-09', NULL, NULL, 'todo', NULL, 0),
             ('Someday', 'someday', NULL, NULL, NULL, 'todo', NULL, 0)"
            ),
        )
        .await
        .unwrap();

        let tasks = today(&pool, date(DAY)).await.unwrap();
        let titles: Vec<_> = tasks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Gym",     // scheduled 07:30 (done, still on the timeline)
                "Dentist", // scheduled 16:00
                "Overdue deadline",
                "Due today (week task)",
                "Plan today",
                "Carried over",
                "Finished today",
            ]
        );

        let overdue: Vec<_> = tasks
            .iter()
            .filter(|t| t.is_overdue(date(DAY)))
            .map(|t| t.title.as_str())
            .collect();
        assert_eq!(overdue, ["Overdue deadline", "Carried over"]);
    }

    #[tokio::test]
    async fn database_rules() {
        let pool = pool().await;
        // someday has no date; every other horizon needs one
        assert!(
            insert(
                &pool,
                "('x', 'someday', '2026-03-10', NULL, NULL, 'todo', NULL, 0)"
            )
            .await
            .is_err()
        );
        assert!(
            insert(&pool, "('x', 'week', NULL, NULL, NULL, 'todo', NULL, 0)")
                .await
                .is_err()
        );
        // done <=> done_at
        assert!(
            insert(
                &pool,
                "('x', 'today', '2026-03-10', NULL, NULL, 'done', NULL, 0)"
            )
            .await
            .is_err()
        );
        assert!(
            insert(
                &pool,
                "('x', 'today', '2026-03-10', NULL, NULL, 'todo', 5, 0)"
            )
            .await
            .is_err()
        );
        // unknown status
        assert!(
            insert(
                &pool,
                "('x', 'today', '2026-03-10', NULL, NULL, 'later', NULL, 0)"
            )
            .await
            .is_err()
        );
        // only one task 'doing'
        insert(
            &pool,
            "('a', 'today', '2026-03-10', NULL, NULL, 'doing', NULL, 0)",
        )
        .await
        .unwrap();
        assert!(
            insert(
                &pool,
                "('b', 'today', '2026-03-10', NULL, NULL, 'doing', NULL, 0)"
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn one_running_time_entry_and_cascade() {
        let pool = pool().await;
        insert(
            &pool,
            "('a', 'today', '2026-03-10', NULL, NULL, 'todo', NULL, 0)",
        )
        .await
        .unwrap();
        let entry = |ended: &str| {
            format!(
                "INSERT INTO time_entries (task_id, started_at, ended_at) VALUES (1, 100, {ended})"
            )
        };
        sqlx::query(sqlx::AssertSqlSafe(entry("200")))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(entry("NULL")))
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            sqlx::query(sqlx::AssertSqlSafe(entry("NULL")))
                .execute(&pool)
                .await
                .is_err(),
            "second running entry"
        );
        assert!(
            sqlx::query(sqlx::AssertSqlSafe(entry("50")))
                .execute(&pool)
                .await
                .is_err(),
            "ends before it starts"
        );

        sqlx::query("DELETE FROM tasks WHERE id = 1")
            .execute(&pool)
            .await
            .unwrap();
        let (left,): (i64,) = sqlx::query_as("SELECT count(*) FROM time_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0, "entries go with their task");
    }
}
