//! End-of-day review (#40): the day's stats per block and task, and
//! the AI's one line per item plus an honest verdict on top.

use std::{sync::Arc, time::Duration};

use chrono::{Local, NaiveDate, NaiveTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqlitePool;

use crate::{
    admin::Status,
    ai::{self, Ai},
    calendar::local_midnight,
    mastery::{self, WeakTopic},
    routine,
};

/// What happened today, as stored in `daily_reviews.stats_json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub date: String,
    pub blocks: Vec<BlockStat>,
    pub tasks: Vec<TaskStat>,
    /// Study cards rated Again (#73). Missing in reviews from before.
    #[serde(default)]
    pub missed: Vec<MissedCard>,
    /// Topics to re-study (#74).
    #[serde(default)]
    pub weak: Vec<WeakTopic>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MissedCard {
    pub topic: String,
    pub question: String,
    /// The questions I saved that day to understand it.
    pub follow_ups: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockStat {
    pub name: String,
    pub color: String,
    /// "06:30–07:30"
    pub time: String,
    pub planned_min: i64,
    pub actual_min: i64,
    pub skipped: bool,
    pub notes: Vec<String>,
}

/// A task done today, timed today, or planned for today.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskStat {
    pub title: String,
    pub project: Option<String>,
    pub estimate_min: Option<i64>,
    pub actual_min: i64,
    pub done: bool,
    pub notes: Vec<String>,
}

/// The AI's answer: one line per item (by id, "b0" or "t0") and a verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub lines: Vec<Line>,
    pub verdict: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub id: String,
    pub line: String,
}

/// What `daily_reviews.summary_text` holds.
#[derive(Debug, Clone, PartialEq)]
pub enum Written {
    Summary(Summary),
    /// No summary, and why (no API key, an API error, nothing to review).
    Note(String),
}

/// Why there's no written review without a key.
fn no_key() -> String {
    format!("{} for a written review.", ai::NO_KEY)
}

impl Written {
    fn to_text(&self) -> String {
        match self {
            Written::Summary(s) => serde_json::to_string(s).expect("summary serializes"),
            Written::Note(n) => n.clone(),
        }
    }

    fn from_text(text: &str) -> Self {
        match serde_json::from_str(text) {
            Ok(s) => Written::Summary(s),
            Err(_) if text.is_empty() => Written::Note(no_key()),
            Err(_) => Written::Note(text.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub date: NaiveDate,
    pub stats: Stats,
    pub written: Written,
    pub generated_at: i64,
}

/// One row of the review, block or task, ready to show.
pub struct Item {
    pub name: String,
    pub color: Option<String>,
    pub meta: String,
    pub status: Status,
    pub notes: Vec<String>,
    pub line: Option<String>,
}

/// "45 min", "1 h 05 min", "2 h".
pub fn duration(min: i64) -> String {
    match (min / 60, min % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m:02} min"),
    }
}

impl BlockStat {
    pub fn status(&self) -> Status {
        if self.skipped {
            Status::Cancelled
        } else if self.actual_min > 0 || !self.notes.is_empty() {
            Status::Landed
        } else {
            Status::Delayed
        }
    }
}

impl TaskStat {
    pub fn status(&self) -> Status {
        if self.done {
            Status::Landed
        } else {
            Status::Delayed
        }
    }
}

impl Review {
    pub fn summary(&self) -> Option<&Summary> {
        match &self.written {
            Written::Summary(s) => Some(s),
            Written::Note(_) => None,
        }
    }

    pub fn verdict(&self) -> Option<&str> {
        self.summary().map(|s| s.verdict.as_str())
    }

    /// Why there's no written review.
    pub fn note(&self) -> Option<&str> {
        match &self.written {
            Written::Note(n) => Some(n),
            Written::Summary(_) => None,
        }
    }

    fn line(&self, id: &str) -> Option<String> {
        self.summary()?
            .lines
            .iter()
            .find(|l| l.id == id)
            .map(|l| l.line.clone())
    }

    /// Routine blocks by start time.
    pub fn blocks(&self) -> Vec<Item> {
        let blocks = self.stats.blocks.iter().enumerate().map(|(i, b)| Item {
            name: b.name.clone(),
            color: Some(b.color.clone()),
            meta: if b.skipped {
                format!("{} · skipped", b.time)
            } else {
                format!(
                    "{} · {} of {}",
                    b.time,
                    duration(b.actual_min),
                    duration(b.planned_min)
                )
            },
            status: b.status(),
            notes: b.notes.clone(),
            line: self.line(&format!("b{i}")),
        });
        blocks.collect()
    }

    /// Tasks, landed first.
    pub fn tasks(&self) -> Vec<Item> {
        let tasks = self.stats.tasks.iter().enumerate().map(|(i, t)| {
            let mut meta: Vec<String> = t.project.iter().cloned().collect();
            if t.actual_min > 0 {
                meta.push(format!("{} logged", duration(t.actual_min)));
            }
            if let Some(e) = t.estimate_min {
                meta.push(format!("est. {}", duration(e)));
            }
            Item {
                name: t.title.clone(),
                color: None,
                meta: meta.join(" · "),
                status: t.status(),
                notes: t.notes.clone(),
                line: self.line(&format!("t{i}")),
            }
        });
        tasks.collect()
    }

    /// "4 h 10 min of 7 h on the routine · 1 skipped · 2 of 3 tasks landed"
    pub fn totals(&self) -> String {
        let s = &self.stats;
        let mut parts = Vec::new();
        if !s.blocks.is_empty() {
            let planned: i64 = s.blocks.iter().map(|b| b.planned_min).sum();
            let actual: i64 = s.blocks.iter().map(|b| b.actual_min).sum();
            parts.push(format!(
                "{} of {} on the routine",
                duration(actual),
                duration(planned)
            ));
            let skipped = s.blocks.iter().filter(|b| b.skipped).count();
            if skipped > 0 {
                parts.push(format!("{skipped} skipped"));
            }
        }
        if !s.tasks.is_empty() {
            let done = s.tasks.iter().filter(|t| t.done).count();
            parts.push(format!("{done} of {} tasks landed", s.tasks.len()));
        }
        match s.missed.len() {
            0 => {}
            1 => parts.push("1 card missed".into()),
            n => parts.push(format!("{n} cards missed")),
        }
        if parts.is_empty() {
            "Nothing planned or logged".into()
        } else {
            parts.join(" · ")
        }
    }
}

fn hhmm(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map_or_else(String::new, |t| t.format("%H:%M").to_string())
}

/// The day's stats; a running timer counts up to `now`.
pub async fn build(pool: &SqlitePool, date: NaiveDate, now: i64) -> sqlx::Result<Stats> {
    let date_s = date.to_string();
    let notes: Vec<(Option<i64>, Option<i64>, String)> = sqlx::query_as(
        "SELECT block_id, task_id, text FROM daily_notes WHERE date = ? ORDER BY created_at, id",
    )
    .bind(&date_s)
    .fetch_all(pool)
    .await?;
    let blocks = routine::day(pool, date, now)
        .await?
        .into_iter()
        .map(|d| BlockStat {
            notes: notes
                .iter()
                .filter(|n| n.0 == Some(d.block.id))
                .map(|n| n.2.clone())
                .collect(),
            name: d.block.name,
            color: d.block.color,
            time: format!("{}–{}", hhmm(d.start), hhmm(d.end)),
            planned_min: d.block.duration_min,
            actual_min: d.logged / 60,
            skipped: d.skipped,
        })
        .collect();

    let from = local_midnight(date).timestamp();
    let to = local_midnight(date + chrono::Days::new(1)).timestamp();
    type Row = (i64, String, Option<String>, Option<i64>, bool, Option<i64>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.id, t.title, p.name, t.duration_min, t.status = 'done',
                (SELECT sum(coalesce(e.ended_at, ?1) - e.started_at) FROM time_entries e
                 WHERE e.task_id = t.id AND e.started_at >= ?2 AND e.started_at < ?3)
         FROM tasks t LEFT JOIN projects p ON p.id = t.project_id
         WHERE (t.done_at >= ?2 AND t.done_at < ?3)
            OR (t.scheduled_start >= ?2 AND t.scheduled_start < ?3)
            OR (t.horizon = 'today' AND t.horizon_date = ?4)
            OR EXISTS (SELECT 1 FROM time_entries e
                       WHERE e.task_id = t.id AND e.started_at >= ?2 AND e.started_at < ?3)
         ORDER BY t.status != 'done', t.done_at, t.id",
    )
    .bind(now)
    .bind(from)
    .bind(to)
    .bind(&date_s)
    .fetch_all(pool)
    .await?;
    let tasks = rows
        .into_iter()
        .map(|(id, title, project, estimate, done, secs)| TaskStat {
            title,
            project,
            estimate_min: estimate,
            actual_min: secs.unwrap_or(0).max(0) / 60,
            done,
            notes: notes
                .iter()
                .filter(|n| n.1 == Some(id))
                .map(|n| n.2.clone())
                .collect(),
        })
        .collect();
    let missed: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT c.id, t.name, c.question FROM cards c JOIN topics t ON t.id = c.topic_id
         WHERE EXISTS (SELECT 1 FROM review_log l
                       WHERE l.card_id = c.id AND l.rating = 1
                         AND l.reviewed_at >= ? AND l.reviewed_at < ?)
         ORDER BY t.name COLLATE NOCASE, c.id",
    )
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await?;
    let follow_ups: Vec<(i64, String)> = sqlx::query_as(
        "SELECT followup_of, question FROM cards
         WHERE followup_of IS NOT NULL AND created_at >= ? AND created_at < ? ORDER BY id",
    )
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await?;
    let missed = missed
        .into_iter()
        .map(|(id, topic, question)| MissedCard {
            topic,
            question,
            follow_ups: follow_ups
                .iter()
                .filter(|f| f.0 == id)
                .map(|f| f.1.clone())
                .collect(),
        })
        .collect();
    Ok(Stats {
        date: date_s,
        blocks,
        tasks,
        missed,
        // As it stood that day, for an older day.
        weak: mastery::weak(pool, now.min(to - 1)).await?,
    })
}

const SYSTEM: &str = "You write the end-of-day review for one person, shown on their TV at night. \
They plan each day as routine blocks (habits such as reading, gym, Rust, piano, projects, games) \
and tasks, time what they do, and note what they did or learned. \
Speak to them as \"you\", plainly and honestly: no cheerleading, no filler. \
For every item write one short line (at most 12 words, it has to fit one row on the TV) on what was done or learned, from their notes and times; \
if nothing was logged or it was skipped, say so. Use each item's id. \
Then a verdict of 2 to 4 sentences: did today move them forward or was time wasted, \
and one concrete thing to change tomorrow. Games and rest are fine in their planned time; \
call them out only when they ran over or pushed other blocks out. \
\"missed_cards\" are study questions they got wrong today, with the new questions they saved to understand them; \
they get no line, but name the topic in the verdict when it matters. \
\"weak_topics\" are topics they aren't really learning. Name each one in the verdict and suggest a re-study session for tomorrow in one extra sentence: \
the topic, 20 to 45 minutes, and what to re-read, going by the missed cards and their sources.";

fn schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["lines", "verdict"],
        "properties": {
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "line"],
                    "properties": {
                        "id": { "type": "string" },
                        "line": { "type": "string" }
                    }
                }
            },
            "verdict": { "type": "string" }
        }
    })
}

/// The day as the AI reads it.
fn prompt(stats: &Stats) -> String {
    let blocks = stats.blocks.iter().enumerate().map(|(i, b)| {
        json!({
            "id": format!("b{i}"),
            "kind": "routine block",
            "name": b.name,
            "planned": format!("{} ({} min)", b.time, b.planned_min),
            "logged_min": b.actual_min,
            "skipped": b.skipped,
            "notes": b.notes,
        })
    });
    let tasks = stats.tasks.iter().enumerate().map(|(i, t)| {
        json!({
            "id": format!("t{i}"),
            "kind": "task",
            "name": t.title,
            "project": t.project,
            "estimate_min": t.estimate_min,
            "logged_min": t.actual_min,
            "done": t.done,
            "notes": t.notes,
        })
    });
    let items: Vec<_> = blocks.chain(tasks).collect();
    json!({ "date": stats.date, "items": items, "missed_cards": stats.missed, "weak_topics": stats.weak }).to_string()
}

/// The AI's lines for the known ids only, and a verdict that isn't empty.
fn check(stats: &Stats, v: serde_json::Value) -> Result<Summary, String> {
    let mut s: Summary =
        serde_json::from_value(v).map_err(|e| format!("answer has the wrong shape: {e}"))?;
    let known = |id: &str| {
        let n = |p: &str| id.strip_prefix(p).and_then(|n| n.parse::<usize>().ok());
        n("b").is_some_and(|i| i < stats.blocks.len())
            || n("t").is_some_and(|i| i < stats.tasks.len())
    };
    s.lines
        .retain(|l| known(&l.id) && !l.line.trim().is_empty());
    if s.verdict.trim().is_empty() {
        return Err("the answer has no verdict".into());
    }
    Ok(s)
}

async fn write(ai: Option<&Ai>, stats: &Stats) -> Written {
    let Some(ai) = ai else {
        return Written::Note(no_key());
    };
    if stats.blocks.is_empty()
        && stats.tasks.is_empty()
        && stats.missed.is_empty()
        && stats.weak.is_empty()
    {
        return Written::Note("Nothing planned or logged today.".into());
    }
    match ai.json(SYSTEM, &prompt(stats), schema()).await {
        Ok(v) => match check(stats, v) {
            Ok(s) => Written::Summary(s),
            Err(e) => Written::Note(format!("The AI couldn't write the review: {e}.")),
        },
        Err(e) => {
            eprintln!("review: {e}");
            Written::Note(format!("The AI couldn't write the review: {e}."))
        }
    }
}

/// Builds the stats, asks the AI, and stores the review (replacing the day's).
pub async fn generate(
    pool: &SqlitePool,
    ai: Option<&Ai>,
    date: NaiveDate,
    now: i64,
) -> sqlx::Result<Review> {
    let stats = build(pool, date, now).await?;
    let written = write(ai, &stats).await;
    sqlx::query(
        "INSERT OR REPLACE INTO daily_reviews (date, stats_json, summary_text, generated_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(date.to_string())
    .bind(serde_json::to_string(&stats).expect("stats serialize"))
    .bind(written.to_text())
    .bind(now)
    .execute(pool)
    .await?;
    Ok(Review {
        date,
        stats,
        written,
        generated_at: now,
    })
}

fn from_row((date, stats, text, at): (String, String, String, i64)) -> Option<Review> {
    Some(Review {
        date: date.parse().ok()?,
        stats: serde_json::from_str(&stats).ok()?,
        written: Written::from_text(&text),
        generated_at: at,
    })
}

pub async fn get(pool: &SqlitePool, date: NaiveDate) -> sqlx::Result<Option<Review>> {
    let row = sqlx::query_as(
        "SELECT date, stats_json, summary_text, generated_at FROM daily_reviews WHERE date = ?",
    )
    .bind(date.to_string())
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(from_row))
}

/// The last 90 days with a review, newest first.
pub async fn history(pool: &SqlitePool) -> sqlx::Result<Vec<Review>> {
    let rows = sqlx::query_as(
        "SELECT date, stats_json, summary_text, generated_at FROM daily_reviews
         ORDER BY date DESC LIMIT 90",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().filter_map(from_row).collect())
}

/// Background task: once it's `at` or later, review today if it has no review yet.
pub fn spawn(pool: SqlitePool, ai: Option<Arc<Ai>>, at: NaiveTime) {
    tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_secs(60));
        loop {
            every.tick().await;
            let local = Local::now();
            if local.time() < at {
                continue;
            }
            let date = local.date_naive();
            match get(&pool, date).await {
                Ok(None) => {}
                Ok(Some(_)) => continue,
                Err(e) => {
                    eprintln!("review: {e}");
                    continue;
                }
            }
            let now = chrono::Utc::now().timestamp();
            if let Err(e) = generate(&pool, ai.as_deref(), date, now).await {
                eprintln!("review: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> Stats {
        Stats {
            date: "2026-12-09".into(),
            blocks: vec![
                BlockStat {
                    name: "Rust".into(),
                    color: "#ff6600".into(),
                    time: "18:00–19:00".into(),
                    planned_min: 60,
                    actual_min: 75,
                    skipped: false,
                    notes: vec!["Lifetimes".into()],
                },
                BlockStat {
                    name: "Gym".into(),
                    color: "#00aaff".into(),
                    time: "07:30–09:00".into(),
                    planned_min: 90,
                    actual_min: 0,
                    skipped: true,
                    notes: vec![],
                },
            ],
            tasks: vec![TaskStat {
                title: "Pay rent".into(),
                project: Some("Home".into()),
                estimate_min: Some(15),
                actual_min: 0,
                done: true,
                notes: vec![],
            }],
            missed: vec![],
            weak: vec![],
        }
    }

    #[test]
    fn labels_and_totals() {
        assert_eq!(duration(0), "0 min");
        assert_eq!(duration(45), "45 min");
        assert_eq!(duration(65), "1 h 05 min");
        assert_eq!(duration(120), "2 h");
        let r = Review {
            date: "2026-12-09".parse().unwrap(),
            stats: stats(),
            written: Written::Summary(Summary {
                lines: vec![Line {
                    id: "b0".into(),
                    line: "Ran over on lifetimes.".into(),
                }],
                verdict: "Good day.".into(),
            }),
            generated_at: 0,
        };
        assert_eq!(
            r.totals(),
            "1 h 15 min of 2 h 30 min on the routine · 1 skipped · 1 of 1 tasks landed"
        );
        let items: Vec<Item> = r.blocks().into_iter().chain(r.tasks()).collect();
        assert_eq!(items[0].meta, "18:00–19:00 · 1 h 15 min of 1 h");
        assert_eq!(items[0].status, Status::Landed);
        assert_eq!(items[0].line.as_deref(), Some("Ran over on lifetimes."));
        assert_eq!(items[1].meta, "07:30–09:00 · skipped");
        assert_eq!(items[1].status, Status::Cancelled);
        assert_eq!(items[1].line, None);
        assert_eq!(items[2].meta, "Home · est. 15 min");
        assert_eq!(items[2].status, Status::Landed);
        assert_eq!(r.verdict(), Some("Good day."));
        assert_eq!(r.note(), None);
    }

    #[test]
    fn stored_text_round_trips() {
        let s = Written::Summary(Summary {
            lines: vec![],
            verdict: "ok".into(),
        });
        assert_eq!(Written::from_text(&s.to_text()), s);
        let n = Written::Note("The AI couldn't write the review: HTTP 500.".into());
        assert_eq!(Written::from_text(&n.to_text()), n);
        assert_eq!(Written::from_text(""), Written::Note(no_key()));
    }

    #[test]
    fn checks_the_answer() {
        let s = stats();
        let ok = check(
            &s,
            json!({"lines": [
                {"id": "b0", "line": "Did lifetimes."},
                {"id": "b9", "line": "Made up."},
                {"id": "t0", "line": " "},
                {"id": "t0x", "line": "Bad id."}
            ], "verdict": "Forward."}),
        )
        .unwrap();
        assert_eq!(ok.lines.len(), 1);
        assert!(check(&s, json!({"lines": [], "verdict": " "})).is_err());
        assert!(check(&s, json!({"verdict": "x"})).is_err());
        let p = prompt(&s);
        assert!(p.contains(r#""id":"b1""#) && p.contains(r#""id":"t0""#));
        assert!(p.contains("Lifetimes"));
    }
}
