//! Tasks and projects (#21), edited from the admin pages (#23).

use chrono::{Datelike, Days, Local, NaiveDate, TimeZone};
use sqlx::{Sqlite, SqlitePool, Transaction};

use crate::calendar::{local_midnight, local_to_utc};

/// Horizon values with their labels, in picker order (Today is the default).
pub const HORIZONS: [(&str, &str); 4] = [
    ("today", "Today"),
    ("week", "This week"),
    ("month", "This month"),
    ("someday", "Someday"),
];

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Task {
    pub id: i64,
    pub project_id: Option<i64>,
    /// Project name, joined in.
    pub project: Option<String>,
    pub title: String,
    pub notes: String,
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

/// Changes from the edit form, already validated (see `admin::parse_edit`).
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    pub title: String,
    pub notes: String,
    pub project: Option<String>,
    pub due_date: Option<NaiveDate>,
    pub scheduled_start: Option<i64>,
    pub duration_min: Option<i64>,
    pub horizon: String,
    pub horizon_date: Option<NaiveDate>,
}

const SELECT: &str = "SELECT t.id, t.project_id, p.name AS project, t.title, t.notes, t.due_date,
        t.scheduled_start, t.duration_min, t.horizon, t.horizon_date, t.status, t.done_at
    FROM tasks t LEFT JOIN projects p ON p.id = t.project_id";

fn ymd(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

pub fn week_start(d: NaiveDate) -> NaiveDate {
    d - Days::new(d.weekday().num_days_from_monday().into())
}

/// The date a horizon belongs to: the day, the week's Monday, the month's
/// first day, or none for someday.
pub fn horizon_date(horizon: &str, d: NaiveDate) -> Option<NaiveDate> {
    match horizon {
        "today" => Some(d),
        "week" => Some(week_start(d)),
        "month" => d.with_day(1),
        _ => None,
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
    let start = local_midnight(date).timestamp();
    let end = local_midnight(date + Days::new(1)).timestamp();
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE (t.status != 'done' AND t.horizon = 'today' AND t.horizon_date <= ?1)
            OR (t.status != 'done' AND t.due_date <= ?1)
            OR (t.scheduled_start >= ?2 AND t.scheduled_start < ?3)
            OR (t.done_at >= ?2 AND t.done_at < ?3)
         ORDER BY t.scheduled_start IS NULL, t.scheduled_start, t.due_date IS NULL, t.due_date, t.id"
    )))
    .bind(ymd(date))
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await
}

/// Tasks with a time on `date`, done or not, by time (#57).
pub async fn scheduled_on(pool: &SqlitePool, date: NaiveDate) -> sqlx::Result<Vec<Task>> {
    let start = local_midnight(date).timestamp();
    let end = local_midnight(date + Days::new(1)).timestamp();
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE t.scheduled_start >= ?1 AND t.scheduled_start < ?2
         ORDER BY t.scheduled_start, t.id"
    )))
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await
}

/// Open tasks on `date` without a time yet (#57): planned for that day or
/// due that day. With `carry` (the day is today) also the ones carried over
/// from earlier days and the overdue ones, as in `today`.
pub async fn unscheduled_on(
    pool: &SqlitePool,
    date: NaiveDate,
    carry: bool,
) -> sqlx::Result<Vec<Task>> {
    let op = if carry { "<=" } else { "=" };
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE t.status != 'done' AND t.scheduled_start IS NULL
           AND ((t.horizon = 'today' AND t.horizon_date {op} ?1) OR t.due_date {op} ?1)
         ORDER BY t.due_date IS NULL, t.due_date, t.horizon_date, t.id"
    )))
    .bind(ymd(date))
    .fetch_all(pool)
    .await
}

/// Puts a task on `date`, at `start` (Unix seconds) or without a time, with
/// its length (#57). False when the task is missing.
pub async fn set_time(
    pool: &SqlitePool,
    id: i64,
    date: NaiveDate,
    start: Option<i64>,
    duration_min: Option<i64>,
) -> sqlx::Result<bool> {
    let changed = sqlx::query(
        "UPDATE tasks SET scheduled_start = ?, duration_min = ?, horizon = 'today', horizon_date = ?
         WHERE id = ?",
    )
    .bind(start)
    .bind(duration_min)
    .bind(ymd(date))
    .bind(id)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(changed == 1)
}

/// Adds a task straight onto `date`, with or without a time (#57).
pub async fn create_on(
    pool: &SqlitePool,
    title: &str,
    date: NaiveDate,
    start: Option<i64>,
    duration_min: Option<i64>,
    now: i64,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO tasks (title, horizon, horizon_date, scheduled_start, duration_min, created_at)
         VALUES (?, 'today', ?, ?, ?, ?) RETURNING id",
    )
    .bind(title)
    .bind(ymd(date))
    .bind(start)
    .bind(duration_min)
    .bind(now)
    .fetch_one(pool)
    .await
}

/// Open tasks planned for a day after `date`, soonest first.
pub async fn upcoming(pool: &SqlitePool, date: NaiveDate) -> sqlx::Result<Vec<Task>> {
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE t.status != 'done' AND t.horizon = 'today' AND t.horizon_date > ?1
           AND (t.due_date IS NULL OR t.due_date > ?1)
         ORDER BY t.horizon_date, t.scheduled_start IS NULL, t.scheduled_start, t.id"
    )))
    .bind(ymd(date))
    .fetch_all(pool)
    .await
}

/// Open tasks with a week, month or someday horizon (not already in `today`
/// because of their deadline).
pub async fn open_in(pool: &SqlitePool, horizon: &str, date: NaiveDate) -> sqlx::Result<Vec<Task>> {
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE t.status != 'done' AND t.horizon = ?1 AND (t.due_date IS NULL OR t.due_date > ?2)
         ORDER BY t.horizon_date, t.due_date IS NULL, t.due_date, t.id"
    )))
    .bind(horizon)
    .bind(ymd(date))
    .fetch_all(pool)
    .await
}

/// A project's tasks, done and in all, for the TV's progress bars.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Progress {
    pub name: String,
    pub done: i64,
    pub total: i64,
}

/// Projects that aren't done and have at least one task, by name.
pub async fn progress(pool: &SqlitePool) -> sqlx::Result<Vec<Progress>> {
    sqlx::query_as::<_, Progress>(
        "SELECT p.name, sum(t.status = 'done') AS done, count(*) AS total
         FROM projects p JOIN tasks t ON t.project_id = p.id
         WHERE p.status != 'done'
         GROUP BY p.id
         ORDER BY p.name COLLATE NOCASE",
    )
    .fetch_all(pool)
    .await
}

pub async fn get(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<Task>> {
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!("{SELECT} WHERE t.id = ?")))
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn project_names(pool: &SqlitePool) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar("SELECT name FROM projects WHERE status != 'done' ORDER BY name")
        .fetch_all(pool)
        .await
}

/// Quick add: a title and a horizon picked on `date`.
pub async fn create(
    pool: &SqlitePool,
    title: &str,
    horizon: &str,
    date: NaiveDate,
    now: i64,
) -> sqlx::Result<i64> {
    sqlx::query_scalar(
        "INSERT INTO tasks (title, horizon, horizon_date, created_at) VALUES (?, ?, ?, ?) RETURNING id",
    )
    .bind(title)
    .bind(horizon)
    .bind(horizon_date(horizon, date).map(ymd))
    .bind(now)
    .fetch_one(pool)
    .await
}

/// Finds a project by name (case-insensitive) or creates it.
async fn project_id(tx: &mut Transaction<'_, Sqlite>, name: &str, now: i64) -> sqlx::Result<i64> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT id FROM projects WHERE name = ? COLLATE NOCASE")
            .bind(name)
            .fetch_optional(&mut **tx)
            .await?;
    match found {
        Some(id) => Ok(id),
        None => {
            sqlx::query_scalar("INSERT INTO projects (name, created_at) VALUES (?, ?) RETURNING id")
                .bind(name)
                .bind(now)
                .fetch_one(&mut **tx)
                .await
        }
    }
}

/// Saves the edit form. A task with a time belongs to that day, so
/// scheduling it sets the horizon to that day; otherwise the horizon date is
/// snapped to its day / week / month (`today` when missing).
pub async fn update(
    pool: &SqlitePool,
    id: i64,
    e: &Edit,
    today: NaiveDate,
    now: i64,
) -> sqlx::Result<bool> {
    let (horizon, date) = match e.scheduled_start {
        Some(ts) => {
            let day = Local
                .timestamp_opt(ts, 0)
                .single()
                .map_or(today, |t| t.date_naive());
            ("today", Some(day))
        }
        None => (
            e.horizon.as_str(),
            horizon_date(&e.horizon, e.horizon_date.unwrap_or(today)),
        ),
    };
    let mut tx = pool.begin().await?;
    let project = match &e.project {
        Some(name) => Some(project_id(&mut tx, name, now).await?),
        None => None,
    };
    let changed = sqlx::query(
        "UPDATE tasks SET title = ?, notes = ?, project_id = ?, due_date = ?, scheduled_start = ?,
                duration_min = ?, horizon = ?, horizon_date = ?
         WHERE id = ?",
    )
    .bind(&e.title)
    .bind(&e.notes)
    .bind(project)
    .bind(e.due_date.map(ymd))
    .bind(e.scheduled_start)
    .bind(e.duration_min)
    .bind(horizon)
    .bind(date.map(ymd))
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(changed == 1)
}

/// Done <-> not done. (SQLite evaluates every SET expression with the old row.)
/// Finishing the task that's "doing now" also stops its timer.
pub async fn toggle_done(pool: &SqlitePool, id: i64, now: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE time_entries SET ended_at = ? WHERE ended_at IS NULL AND task_id = ?")
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let changed = sqlx::query(
        "UPDATE tasks SET
            status  = CASE WHEN status = 'done' THEN 'todo' ELSE 'done' END,
            done_at = CASE WHEN status = 'done' THEN NULL ELSE ? END
         WHERE id = ?",
    )
    .bind(now)
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(changed == 1)
}

/// What I'm doing right now (#25): the task or routine block (#39) with the
/// running time entry.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Doing {
    pub task_id: Option<i64>,
    pub block_id: Option<i64>,
    /// The task's title or the block's name.
    pub title: String,
    pub project: Option<String>,
    /// Unix seconds, when this run started.
    pub since: i64,
}

impl Doing {
    /// Its page on the phone.
    pub fn href(&self) -> String {
        match (self.task_id, self.block_id) {
            (Some(t), _) => format!("/admin/tasks/{t}"),
            (_, Some(b)) => format!("/admin/blocks/{b}"),
            _ => "/admin".into(),
        }
    }
}

pub async fn doing(pool: &SqlitePool) -> sqlx::Result<Option<Doing>> {
    sqlx::query_as::<_, Doing>(
        "SELECT e.task_id, e.block_id, coalesce(t.title, b.name) AS title,
                p.name AS project, e.started_at AS since
         FROM time_entries e
         LEFT JOIN tasks t ON t.id = e.task_id
         LEFT JOIN routine_blocks b ON b.id = e.block_id
         LEFT JOIN projects p ON p.id = coalesce(t.project_id, b.project_id)
         WHERE e.ended_at IS NULL",
    )
    .fetch_optional(pool)
    .await
}

/// Ends the running time entry (task or block) and puts its task back to
/// 'todo'.
pub(crate) async fn stop_in(tx: &mut Transaction<'_, Sqlite>, now: i64) -> sqlx::Result<bool> {
    let ended = sqlx::query("UPDATE time_entries SET ended_at = ? WHERE ended_at IS NULL")
        .bind(now)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    sqlx::query("UPDATE tasks SET status = 'todo' WHERE status = 'doing'")
        .execute(&mut **tx)
        .await?;
    Ok(ended > 0)
}

/// Starts the timer on a task that isn't done, stopping whatever was
/// running. Starting the task that's already running changes nothing.
/// False when the task is missing or done.
pub async fn start(pool: &SqlitePool, id: i64, now: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let status: Option<String> = sqlx::query_scalar("SELECT status FROM tasks WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    match status.as_deref() {
        None | Some("done") => return Ok(false),
        Some("doing") => return Ok(true),
        _ => {}
    }
    stop_in(&mut tx, now).await?;
    sqlx::query("UPDATE tasks SET status = 'doing' WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO time_entries (task_id, started_at) VALUES (?, ?)")
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// Stops the timer. False when nothing was running.
pub async fn stop(pool: &SqlitePool, now: i64) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    let stopped = stop_in(&mut tx, now).await?;
    tx.commit().await?;
    Ok(stopped)
}

pub async fn delete(pool: &SqlitePool, id: i64) -> sqlx::Result<bool> {
    let gone = sqlx::query("DELETE FROM tasks WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    Ok(gone == 1)
}

// ---------- week and month plans (#57) ----------

/// Where a task can be moved in the plan views.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    /// A day: it shows on that day (horizon today).
    Day(NaiveDate),
    /// A week, by any date in it, without a day yet.
    Week(NaiveDate),
    /// A month, by any date in it, without a week yet.
    Month(NaiveDate),
}

/// Tasks planned for a day from `from` to `to` (both included), done or not,
/// by day, then time.
pub async fn on_days(pool: &SqlitePool, from: NaiveDate, to: NaiveDate) -> sqlx::Result<Vec<Task>> {
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE t.horizon = 'today' AND t.horizon_date BETWEEN ?1 AND ?2
         ORDER BY t.horizon_date, t.scheduled_start IS NULL, t.scheduled_start, t.id"
    )))
    .bind(ymd(from))
    .bind(ymd(to))
    .fetch_all(pool)
    .await
}

/// Tasks planned for a week (no day yet) whose Monday is from `from` to `to`,
/// done or not.
pub async fn in_weeks(
    pool: &SqlitePool,
    from: NaiveDate,
    to: NaiveDate,
) -> sqlx::Result<Vec<Task>> {
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE t.horizon = 'week' AND t.horizon_date BETWEEN ?1 AND ?2
         ORDER BY t.horizon_date, t.status = 'done', t.due_date IS NULL, t.due_date, t.id"
    )))
    .bind(ymd(from))
    .bind(ymd(to))
    .fetch_all(pool)
    .await
}

/// Open tasks of a week or month (`first` = its Monday or 1st) that have no
/// day or week yet. With `carry`, also the open ones left from earlier weeks
/// or months.
pub async fn unplaced(
    pool: &SqlitePool,
    horizon: &str,
    first: NaiveDate,
    carry: bool,
) -> sqlx::Result<Vec<Task>> {
    let op = if carry { "<=" } else { "=" };
    sqlx::query_as::<_, Task>(sqlx::AssertSqlSafe(format!(
        "{SELECT}
         WHERE t.status != 'done' AND t.horizon = ?1 AND t.horizon_date {op} ?2
         ORDER BY t.due_date IS NULL, t.due_date, t.horizon_date, t.id"
    )))
    .bind(horizon)
    .bind(ymd(first))
    .fetch_all(pool)
    .await
}

/// Moves a task. To another day it keeps its time of day; to a week or a
/// month it loses its time (it's no longer on a day). False when missing.
pub async fn move_to(pool: &SqlitePool, id: i64, target: Target) -> sqlx::Result<bool> {
    let Some(current): Option<Option<i64>> =
        sqlx::query_scalar("SELECT scheduled_start FROM tasks WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await?
    else {
        return Ok(false);
    };
    let (horizon, date, start) = match target {
        Target::Day(day) => {
            let start = current
                .and_then(|ts| Local.timestamp_opt(ts, 0).single())
                .map(|t| local_to_utc(day.and_time(t.time())).timestamp());
            ("today", day, start)
        }
        Target::Week(d) => ("week", week_start(d), None),
        Target::Month(d) => ("month", d.with_day(1).expect("day 1 exists"), None),
    };
    sqlx::query("UPDATE tasks SET horizon = ?, horizon_date = ?, scheduled_start = ? WHERE id = ?")
        .bind(horizon)
        .bind(ymd(date))
        .bind(start)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(true)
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

    #[tokio::test]
    async fn start_stop_and_finish() {
        let pool = pool().await;
        let day = date(DAY);
        let a = create(&pool, "Rust book", "today", day, 0).await.unwrap();
        let b = create(&pool, "Piano", "today", day, 0).await.unwrap();
        let entries = || async {
            sqlx::query_as::<_, (i64, i64, Option<i64>)>(
                "SELECT task_id, started_at, ended_at FROM time_entries ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let status = |id| {
            let pool = pool.clone();
            async move { get(&pool, id).await.unwrap().unwrap().status }
        };

        assert_eq!(doing(&pool).await.unwrap(), None);
        assert!(!stop(&pool, 5).await.unwrap(), "nothing running");

        assert!(start(&pool, a, 100).await.unwrap());
        assert!(
            start(&pool, a, 150).await.unwrap(),
            "already running: no-op"
        );
        assert_eq!(
            doing(&pool).await.unwrap(),
            Some(Doing {
                task_id: Some(a),
                block_id: None,
                title: "Rust book".into(),
                project: None,
                since: 100
            })
        );
        assert_eq!(status(a).await, "doing");

        // Starting another task stops the first one.
        assert!(start(&pool, b, 200).await.unwrap());
        assert_eq!(
            (status(a).await, status(b).await),
            ("todo".to_string(), "doing".to_string())
        );
        assert_eq!(entries().await, [(a, 100, Some(200)), (b, 200, None)]);

        assert!(stop(&pool, 260).await.unwrap());
        assert_eq!(status(b).await, "todo");
        assert_eq!(doing(&pool).await.unwrap(), None);

        // Finishing the running task stops its timer; done tasks can't start.
        start(&pool, a, 300).await.unwrap();
        toggle_done(&pool, a, 330).await.unwrap();
        assert_eq!(status(a).await, "done");
        assert_eq!(entries().await.last(), Some(&(a, 300, Some(330))));
        assert_eq!(doing(&pool).await.unwrap(), None);
        assert!(!start(&pool, a, 400).await.unwrap());
        assert!(!start(&pool, 99, 400).await.unwrap(), "missing task");
    }

    #[test]
    fn horizon_dates_snap_to_day_week_month() {
        let wed = date("2026-03-11");
        assert_eq!(horizon_date("today", wed), Some(wed));
        assert_eq!(
            horizon_date("week", wed),
            Some(date("2026-03-09")),
            "Monday"
        );
        assert_eq!(
            horizon_date("week", date("2026-03-09")),
            Some(date("2026-03-09"))
        );
        assert_eq!(horizon_date("month", wed), Some(date("2026-03-01")));
        assert_eq!(horizon_date("someday", wed), None);
    }

    #[tokio::test]
    async fn create_edit_toggle_delete() {
        let pool = pool().await;
        let day = date(DAY);
        let id = create(&pool, "Write README", "week", day, 1).await.unwrap();
        let t = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(
            (t.horizon.as_str(), t.horizon_date.as_deref()),
            ("week", Some("2026-03-09"))
        );
        assert_eq!(open_in(&pool, "week", day).await.unwrap().len(), 1);

        // Scheduling pins it to that day; the project is created by name, then reused.
        let mut edit = Edit {
            title: "Write README".into(),
            notes: "for calenDAr".into(),
            project: Some("calenDAr".into()),
            due_date: Some(date("2026-03-20")),
            scheduled_start: Some(at("2026-03-12", 10, 30)),
            duration_min: Some(60),
            horizon: "week".into(),
            horizon_date: None,
        };
        assert!(update(&pool, id, &edit, day, 2).await.unwrap());
        let t = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(
            (t.horizon.as_str(), t.horizon_date.as_deref()),
            ("today", Some("2026-03-12"))
        );
        assert_eq!(t.project.as_deref(), Some("calenDAr"));
        assert_eq!(
            upcoming(&pool, day).await.unwrap().len(),
            1,
            "tomorrow's task is upcoming"
        );
        edit.project = Some("CALENDAR".into());
        update(&pool, id, &edit, day, 3).await.unwrap();
        assert_eq!(
            project_names(&pool).await.unwrap(),
            ["calenDAr"],
            "same project, any case"
        );

        // Unscheduled again: the horizon date snaps to the month.
        edit.scheduled_start = None;
        edit.horizon = "month".into();
        edit.horizon_date = Some(date("2026-04-17"));
        update(&pool, id, &edit, day, 4).await.unwrap();
        let t = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(t.horizon_date.as_deref(), Some("2026-04-01"));

        assert!(toggle_done(&pool, id, 50).await.unwrap());
        let t = get(&pool, id).await.unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.done_at), ("done", Some(50)));
        assert!(
            open_in(&pool, "month", day).await.unwrap().is_empty(),
            "done tasks leave the lists"
        );
        toggle_done(&pool, id, 60).await.unwrap();
        let t = get(&pool, id).await.unwrap().unwrap();
        assert_eq!((t.status.as_str(), t.done_at), ("todo", None));

        assert_eq!(
            progress(&pool).await.unwrap(),
            [Progress {
                name: "calenDAr".into(),
                done: 0,
                total: 1
            }]
        );
        assert!(delete(&pool, id).await.unwrap());
        assert!(
            progress(&pool).await.unwrap().is_empty(),
            "projects without tasks are left out"
        );
        assert!(get(&pool, id).await.unwrap().is_none());
        assert!(!toggle_done(&pool, id, 70).await.unwrap(), "missing task");
    }

    #[tokio::test]
    async fn plan_a_day() {
        let pool = pool().await;
        let tue = at(DAY, 16, 0);
        insert(
            &pool,
            &format!(
                "('Planned, no time', 'today', '{DAY}', NULL, NULL, 'todo', NULL, 0),
             ('Due that day', 'week', '2026-03-09', '{DAY}', NULL, 'todo', NULL, 0),
             ('Carried over', 'today', '2026-03-08', NULL, NULL, 'todo', NULL, 0),
             ('Dentist', 'today', '{DAY}', NULL, {tue}, 'todo', NULL, 0),
             ('Done, no time', 'today', '{DAY}', NULL, NULL, 'done', 5, 0),
             ('Next day', 'today', '2026-03-11', NULL, NULL, 'todo', NULL, 0)"
            ),
        )
        .await
        .unwrap();
        let titles = |v: Vec<Task>| v.into_iter().map(|t| t.title).collect::<Vec<_>>();
        let day = date(DAY);

        assert_eq!(titles(scheduled_on(&pool, day).await.unwrap()), ["Dentist"]);
        assert_eq!(
            titles(unscheduled_on(&pool, day, false).await.unwrap()),
            ["Due that day", "Planned, no time"],
            "another day: only that day's"
        );
        assert_eq!(
            titles(unscheduled_on(&pool, day, true).await.unwrap()),
            ["Due that day", "Carried over", "Planned, no time"],
            "today: carried over too"
        );

        // Give the carried-over one a time on the 11th: it moves there.
        let wed = date("2026-03-11");
        assert!(
            set_time(&pool, 3, wed, Some(at("2026-03-11", 9, 0)), Some(45))
                .await
                .unwrap()
        );
        let t = get(&pool, 3).await.unwrap().unwrap();
        assert_eq!(
            (t.horizon_date.as_deref(), t.duration_min),
            (Some("2026-03-11"), Some(45))
        );
        assert_eq!(
            titles(scheduled_on(&pool, wed).await.unwrap()),
            ["Carried over"]
        );
        // Clearing the time keeps it on that day.
        set_time(&pool, 3, wed, None, Some(45)).await.unwrap();
        assert_eq!(
            titles(unscheduled_on(&pool, wed, false).await.unwrap()),
            ["Carried over", "Next day"]
        );
        assert!(!set_time(&pool, 99, wed, None, None).await.unwrap());

        let id = create_on(
            &pool,
            "Call mum",
            wed,
            Some(at("2026-03-11", 18, 0)),
            Some(20),
            0,
        )
        .await
        .unwrap();
        let t = get(&pool, id).await.unwrap().unwrap();
        assert_eq!(
            (
                t.horizon.as_str(),
                t.horizon_date.as_deref(),
                t.duration_min
            ),
            ("today", Some("2026-03-11"), Some(20))
        );
    }

    #[tokio::test]
    async fn week_and_month_plans() {
        let pool = pool().await;
        let mon = date("2026-03-09");
        let ins = |title: &str, horizon: &str, hdate: &str, sched: Option<i64>, status: &str| {
            let (title, horizon, hdate, status) = (
                title.to_string(),
                horizon.to_string(),
                hdate.to_string(),
                status.to_string(),
            );
            let pool = pool.clone();
            async move {
                let done_at = (status == "done").then_some(1_i64);
                sqlx::query("INSERT INTO tasks (title, horizon, horizon_date, scheduled_start, status, done_at, created_at) VALUES (?,?,?,?,?,?,0)")
                    .bind(title).bind(horizon).bind(hdate).bind(sched).bind(status).bind(done_at)
                    .execute(&pool).await.unwrap();
            }
        };
        ins(
            "Gym",
            "today",
            "2026-03-10",
            Some(at("2026-03-10", 7, 0)),
            "todo",
        )
        .await;
        ins("Laundry", "today", "2026-03-12", None, "done").await;
        ins("Next Monday", "today", "2026-03-16", None, "todo").await;
        ins("README", "week", "2026-03-09", None, "todo").await;
        ins("Old week", "week", "2026-03-02", None, "todo").await;
        ins("Trip", "month", "2026-03-01", None, "todo").await;

        let days: Vec<_> = on_days(&pool, mon, date("2026-03-15"))
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.title)
            .collect();
        assert_eq!(
            days,
            ["Gym", "Laundry"],
            "this week's days only, done included"
        );
        let week = |carry| unplaced(&pool, "week", mon, carry);
        assert_eq!(week(false).await.unwrap().len(), 1);
        assert_eq!(
            week(true).await.unwrap().len(),
            2,
            "carry brings last week's leftover"
        );
        assert_eq!(
            in_weeks(&pool, date("2026-03-02"), mon)
                .await
                .unwrap()
                .len(),
            2
        );

        // Gym (07:00 Tuesday) moved to Thursday keeps 07:00.
        assert!(
            move_to(&pool, 1, Target::Day(date("2026-03-12")))
                .await
                .unwrap()
        );
        let t = get(&pool, 1).await.unwrap().unwrap();
        assert_eq!(
            (t.horizon_date.as_deref(), t.scheduled_start),
            (Some("2026-03-12"), Some(at("2026-03-12", 7, 0)))
        );
        // To a week: snaps to Monday and loses the time.
        move_to(&pool, 1, Target::Week(date("2026-03-19")))
            .await
            .unwrap();
        let t = get(&pool, 1).await.unwrap().unwrap();
        assert_eq!(
            (
                t.horizon.as_str(),
                t.horizon_date.as_deref(),
                t.scheduled_start
            ),
            ("week", Some("2026-03-16"), None)
        );
        // To a month: snaps to the 1st.
        move_to(&pool, 6, Target::Month(date("2026-04-20")))
            .await
            .unwrap();
        assert_eq!(
            get(&pool, 6)
                .await
                .unwrap()
                .unwrap()
                .horizon_date
                .as_deref(),
            Some("2026-04-01")
        );
        assert!(
            !move_to(&pool, 99, Target::Day(mon)).await.unwrap(),
            "missing task"
        );
    }
}
