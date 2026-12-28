//! Admin pages (#23): tasks from the phone or laptop. Everything here is
//! behind the PIN guard (auth.rs). Plain HTML forms: post, then redirect.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, State},
    http::StatusCode,
    middleware,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
use serde::Deserialize;

use crate::{
    AppState, auth,
    calendar::local_to_utc,
    page, plan_admin, review_admin, routine, routine_admin, study_admin,
    tasks::{self, Edit, HORIZONS, Task},
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/", get(list))
        .route("/tasks", post(quick_add))
        .route("/tasks/{id}", get(edit_form).post(save))
        .route("/tasks/{id}/toggle", post(toggle))
        .route("/tasks/{id}/delete", post(delete))
        .route("/tasks/{id}/start", post(start))
        .route("/stop", post(stop))
        .merge(routine_admin::routes())
        .merge(review_admin::routes())
        .merge(plan_admin::routes())
        .merge(study_admin::routes())
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn_with_state(state, auth::require_admin))
}

pub(crate) fn today() -> NaiveDate {
    Local::now().date_naive()
}

pub(crate) fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

pub(crate) fn server_error(e: sqlx::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
}

pub(crate) fn bad_request(msg: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        format!("{msg}. Go back and try again."),
    )
        .into_response()
}

fn back_to_list() -> Response {
    Redirect::to("/admin").into_response()
}

// ---------- list ----------

/// Short labels for the quick-add segmented control (same values as HORIZONS).
const SEGMENTS: [(&str, &str); 4] = [
    ("today", "Today"),
    ("week", "Week"),
    ("month", "Month"),
    ("someday", "Someday"),
];

/// Where a task stands, shown as a departures-board status.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    Landed,
    InFlight,
    Delayed,
    Boarding,
    OnTime,
    Ready,
    Scheduled,
    Standby,
    /// A routine block I skipped (#39).
    Cancelled,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Landed => "LANDED",
            Status::InFlight => "IN FLIGHT",
            Status::Delayed => "DELAYED",
            Status::Boarding => "BOARDING",
            Status::OnTime => "ON TIME",
            Status::Ready => "READY",
            Status::Scheduled => "SCHEDULED",
            Status::Standby => "STANDBY",
            Status::Cancelled => "CANCELLED",
        }
    }

    /// CSS modifier for the status tag.
    pub fn class(self) -> &'static str {
        match self {
            Status::Landed => "landed",
            Status::Delayed => "delayed",
            Status::Boarding | Status::InFlight => "boarding",
            Status::OnTime | Status::Ready | Status::Scheduled => "open",
            Status::Standby | Status::Cancelled => "standby",
        }
    }
}

/// Done → LANDED; "doing now" (#25) → IN FLIGHT; late → DELAYED; running now → BOARDING; later today or on a
/// coming day → ON TIME; today without a time → READY; week / month →
/// SCHEDULED; someday → STANDBY. A scheduled task whose time has passed and
/// isn't done is DELAYED.
pub fn board_status(t: &Task, date: NaiveDate, now: i64) -> Status {
    if t.status == "done" {
        return Status::Landed;
    }
    if t.status == "doing" {
        return Status::InFlight;
    }
    if t.is_overdue(date) {
        return Status::Delayed;
    }
    if let Some(start) = t.scheduled_start {
        let end = start + t.duration_min.unwrap_or(0) * 60;
        return if now < start {
            Status::OnTime
        } else if now < end {
            Status::Boarding
        } else {
            Status::Delayed
        };
    }
    match t.horizon.as_str() {
        "today" => Status::Ready,
        "someday" => Status::Standby,
        _ => Status::Scheduled,
    }
}

/// The board's left column: "16:00" today, "TUE" for another day, the
/// deadline ("FRI" this week, "DEC 20" later), or the horizon ("WEEK", "DEC",
/// "TBA"), "—" when there's nothing to say.
pub fn board_time(t: &Task, date: NaiveDate) -> String {
    let upper = |s: String| s.to_uppercase();
    if let Some(local) = t
        .scheduled_start
        .and_then(|ts| Local.timestamp_opt(ts, 0).single())
    {
        return if local.date_naive() == date {
            local.format("%H:%M").to_string()
        } else {
            upper(local.format("%a").to_string())
        };
    }
    if let Some(due) = t
        .due_date
        .as_deref()
        .and_then(|d| d.parse::<NaiveDate>().ok())
    {
        let days = (due - date).num_days();
        return upper(
            if (0..7).contains(&days) {
                due.format("%a")
            } else {
                due.format("%b %-d")
            }
            .to_string(),
        );
    }
    match (
        t.horizon.as_str(),
        t.horizon_date
            .as_deref()
            .and_then(|d| d.parse::<NaiveDate>().ok()),
    ) {
        ("week", _) => "WEEK".into(),
        ("month", Some(d)) => upper(d.format("%b").to_string()),
        ("someday", _) => "TBA".into(),
        _ => "—".into(),
    }
}

struct Row {
    id: i64,
    title: String,
    time: String,
    status: Status,
    meta: String,
}

impl Row {
    fn done(&self) -> bool {
        self.status == Status::Landed
    }
}

struct Group {
    title: &'static str,
    rows: Vec<Row>,
}

/// Today's routine block on the board (#39).
struct BlockRow {
    id: i64,
    color: String,
    name: String,
    time: String,
    meta: String,
    status: Status,
    /// Skipped today: drawn dim.
    off: bool,
}

fn block_rows(day: &[routine::DayBlock], now: i64) -> Vec<BlockRow> {
    day.iter()
        .map(|d| {
            let b = &d.block;
            let mut meta = vec![format!("to {}", b.end_time())];
            meta.extend(Some(d.logged_label()).filter(|l| !l.is_empty()));
            meta.extend(b.project.clone());
            BlockRow {
                id: b.id,
                color: b.color.clone(),
                name: b.name.clone(),
                time: b.start_time.clone(),
                meta: meta.join(" · "),
                status: d.status(now),
                off: d.skipped,
            }
        })
        .collect()
}

#[derive(Template)]
#[template(path = "admin.html")]
struct ListPage {
    doing: Option<tasks::Doing>,
    /// Today's routine blocks.
    blocks: Vec<BlockRow>,
    /// The block to ask "What did you do / learn?" about: the one that
    /// ended or stopped last. Older ones wait in the Routine list.
    ask: Option<(i64, String, Status)>,
    segments: [(&'static str, &'static str); 4],
    groups: Vec<Group>,
    empty: bool,
    /// "MON 07 DEC"
    date: String,
    /// "08:42", kept current by the page.
    clock: String,
}

/// "1 h 30 min · due Mar 20 · calenDAr", plus the time when the time column
/// shows only the day.
pub(crate) fn meta(t: &Task, date: NaiveDate) -> String {
    let mut parts = Vec::new();
    if let Some(local) = t
        .scheduled_start
        .and_then(|ts| Local.timestamp_opt(ts, 0).single())
        .filter(|l| l.date_naive() != date)
    {
        parts.push(local.format("%H:%M").to_string());
    }
    if let Some(min) = t.duration_min {
        parts.push(match (min / 60, min % 60) {
            (0, m) => format!("{m} min"),
            (h, 0) => format!("{h} h"),
            (h, m) => format!("{h} h {m} min"),
        });
    }
    if let Some(due) = t
        .due_date
        .as_deref()
        .and_then(|d| d.parse::<NaiveDate>().ok())
    {
        parts.push(format!("due {}", due.format("%b %-d")));
    }
    if let Some(p) = &t.project {
        parts.push(p.clone());
    }
    parts.join(" · ")
}

fn rows(tasks: Vec<Task>, date: NaiveDate, now: i64) -> Vec<Row> {
    tasks
        .into_iter()
        .map(|t| Row {
            id: t.id,
            time: board_time(&t, date),
            status: board_status(&t, date, now),
            meta: meta(&t, date),
            title: t.title,
        })
        .collect()
}

async fn list(State(s): State<AppState>) -> Response {
    let date = today();
    let now = now();
    let result: sqlx::Result<Vec<Group>> = async {
        Ok(vec![
            Group {
                title: "Today",
                rows: rows(tasks::today(&s.pool, date).await?, date, now),
            },
            Group {
                title: "Upcoming",
                rows: rows(tasks::upcoming(&s.pool, date).await?, date, now),
            },
            Group {
                title: "This week",
                rows: rows(tasks::open_in(&s.pool, "week", date).await?, date, now),
            },
            Group {
                title: "This month",
                rows: rows(tasks::open_in(&s.pool, "month", date).await?, date, now),
            },
            Group {
                title: "Someday",
                rows: rows(tasks::open_in(&s.pool, "someday", date).await?, date, now),
            },
        ])
    }
    .await;
    let (doing, day) = match (
        tasks::doing(&s.pool).await,
        routine::day(&s.pool, date, now).await,
    ) {
        (Ok(d), Ok(day)) => (d, day),
        (Err(e), _) | (_, Err(e)) => return server_error(e),
    };
    match result {
        Ok(groups) => {
            let empty = groups.iter().all(|g| g.rows.is_empty()) && day.is_empty();
            let local = Local::now();
            page(ListPage {
                doing,
                blocks: block_rows(&day, now),
                ask: day
                    .iter()
                    .filter(|d| d.needs_note(now))
                    .max_by_key(|d| (d.started, d.end))
                    .map(|d| (d.block.id, d.block.name.clone(), d.status(now))),
                segments: SEGMENTS,
                groups,
                empty,
                date: local.format("%a %d %b").to_string().to_uppercase(),
                clock: local.format("%H:%M").to_string(),
            })
            .await
        }
        Err(e) => server_error(e),
    }
}

// ---------- quick add, toggle, delete ----------

const MAX_TITLE: usize = 200;

#[derive(Deserialize)]
struct QuickAdd {
    title: String,
    #[serde(default)]
    horizon: String,
}

fn valid_horizon(h: &str) -> bool {
    HORIZONS.iter().any(|(v, _)| *v == h)
}

async fn quick_add(State(s): State<AppState>, Form(f): Form<QuickAdd>) -> Response {
    let title = f.title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return bad_request("A task needs a title of up to 200 characters");
    }
    let horizon = if f.horizon.is_empty() {
        "today"
    } else {
        f.horizon.as_str()
    };
    if !valid_horizon(horizon) {
        return bad_request("Unknown horizon");
    }
    match tasks::create(&s.pool, title, horizon, today(), now()).await {
        Ok(_) => back_to_list(),
        Err(e) => server_error(e),
    }
}

/// Done / not done. Landing a task can carry a note on what I did (#39).
async fn toggle(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<routine_admin::NoteForm>,
) -> Response {
    let note = match routine_admin::note_text(&f) {
        Ok(n) => n,
        Err(r) => return r,
    };
    let result = async {
        if !tasks::toggle_done(&s.pool, id, now()).await? {
            return Ok(false);
        }
        if let Some(text) = note {
            let landed = tasks::get(&s.pool, id)
                .await?
                .is_some_and(|t| t.status == "done");
            if landed {
                routine::add_note(&s.pool, today(), None, Some(id), text, now()).await?;
            }
        }
        Ok(true)
    }
    .await;
    match result {
        Ok(true) => back_to_list(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

/// "Doing now" (#25): start a task's timer, stopping whatever was running.
async fn start(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match tasks::start(&s.pool, id, now()).await {
        Ok(true) => back_to_list(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

/// Stops the running timer; nothing running is fine too. A routine block
/// goes on to its page to ask what I did (#39).
async fn stop(State(s): State<AppState>) -> Response {
    let stopped = match tasks::doing(&s.pool).await {
        Ok(d) => d,
        Err(e) => return server_error(e),
    };
    match tasks::stop(&s.pool, now()).await {
        Ok(_) => routine_admin::after_stop(stopped),
        Err(e) => server_error(e),
    }
}

async fn delete(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match tasks::delete(&s.pool, id).await {
        Ok(true) => back_to_list(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

// ---------- edit ----------

#[derive(Template)]
#[template(path = "task_edit.html")]
struct EditPage {
    id: i64,
    title: String,
    notes: String,
    project: String,
    projects: Vec<String>,
    due_date: String,
    scheduled: String,
    duration: String,
    horizon: String,
    horizon_date: String,
    horizons: [(&'static str, &'static str); 4],
    done: bool,
    doing: bool,
}

async fn edit_form(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    let (task, projects) = match (
        tasks::get(&s.pool, id).await,
        tasks::project_names(&s.pool).await,
    ) {
        (Ok(Some(t)), Ok(p)) => (t, p),
        (Ok(None), _) => return StatusCode::NOT_FOUND.into_response(),
        (Err(e), _) | (_, Err(e)) => return server_error(e),
    };
    let scheduled = task
        .scheduled_start
        .and_then(|ts| Local.timestamp_opt(ts, 0).single())
        .map_or_else(String::new, |t| t.format("%Y-%m-%dT%H:%M").to_string());
    page(EditPage {
        id,
        title: task.title,
        notes: task.notes,
        project: task.project.unwrap_or_default(),
        projects,
        due_date: task.due_date.unwrap_or_default(),
        scheduled,
        duration: task.duration_min.map(|m| m.to_string()).unwrap_or_default(),
        horizon: task.horizon,
        horizon_date: task.horizon_date.unwrap_or_default(),
        horizons: HORIZONS,
        done: task.status == "done",
        doing: task.status == "doing",
    })
    .await
}

/// The edit form as sent by the browser: every field is text.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct EditForm {
    title: String,
    notes: String,
    project: String,
    due_date: String,
    scheduled: String,
    duration: String,
    horizon: String,
    horizon_date: String,
}

/// Validates the form at the trust boundary. Empty optional fields are None.
pub fn parse_edit(f: &EditForm) -> Result<Edit, String> {
    let opt = |s: &str| Some(s.trim()).filter(|s| !s.is_empty()).map(str::to_string);
    let title = f.title.trim().to_string();
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return Err("A task needs a title of up to 200 characters".into());
    }
    if !valid_horizon(&f.horizon) {
        return Err("Unknown horizon".into());
    }
    let date = |s: &str, what: &str| -> Result<Option<NaiveDate>, String> {
        opt(s)
            .map(|d| d.parse().map_err(|_| format!("{what} must be a date")))
            .transpose()
    };
    let scheduled_start = opt(&f.scheduled)
        .map(|s| {
            NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M")
                .map(|naive| local_to_utc(naive).timestamp())
                .map_err(|_| "Time must be a date and time".to_string())
        })
        .transpose()?;
    let duration_min = opt(&f.duration)
        .map(|d| match d.parse::<i64>() {
            Ok(m) if (1..=24 * 60).contains(&m) => Ok(m),
            _ => Err("Duration must be 1 to 1440 minutes".to_string()),
        })
        .transpose()?;
    Ok(Edit {
        title,
        notes: f.notes.trim().to_string(),
        project: opt(&f.project).map(|p| p.chars().take(80).collect()),
        due_date: date(&f.due_date, "Deadline")?,
        scheduled_start,
        duration_min,
        horizon: f.horizon.clone(),
        horizon_date: date(&f.horizon_date, "Horizon date")?,
    })
}

async fn save(State(s): State<AppState>, Path(id): Path<i64>, Form(f): Form<EditForm>) -> Response {
    let edit = match parse_edit(&f) {
        Ok(e) => e,
        Err(msg) => return bad_request(&msg),
    };
    match tasks::update(&s.pool, id, &edit, today(), now()).await {
        Ok(true) => back_to_list(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(pairs: &[(&str, &str)]) -> EditForm {
        let mut f = EditForm {
            title: "Gym".into(),
            horizon: "today".into(),
            ..Default::default()
        };
        for (k, v) in pairs {
            let v = v.to_string();
            match *k {
                "title" => f.title = v,
                "project" => f.project = v,
                "due_date" => f.due_date = v,
                "scheduled" => f.scheduled = v,
                "duration" => f.duration = v,
                "horizon" => f.horizon = v,
                "horizon_date" => f.horizon_date = v,
                _ => unreachable!(),
            }
        }
        f
    }

    #[test]
    fn parse_edit_accepts_good_input() {
        let e = parse_edit(&form(&[
            ("title", "  Gym  "),
            ("project", " Health "),
            ("due_date", "2026-03-20"),
            ("scheduled", "2026-03-12T18:00"),
            ("duration", "90"),
        ]))
        .unwrap();
        assert_eq!(e.title, "Gym");
        assert_eq!(e.project.as_deref(), Some("Health"));
        assert_eq!(e.due_date, Some("2026-03-20".parse().unwrap()));
        assert_eq!(e.duration_min, Some(90));
        let naive = NaiveDateTime::parse_from_str("2026-03-12T18:00", "%Y-%m-%dT%H:%M").unwrap();
        assert_eq!(e.scheduled_start, Some(local_to_utc(naive).timestamp()));
        // Empty optional fields are None.
        let e = parse_edit(&form(&[])).unwrap();
        assert_eq!(
            (e.project, e.due_date, e.scheduled_start, e.duration_min),
            (None, None, None, None)
        );
    }

    #[test]
    fn parse_edit_rejects_bad_input() {
        let long = "x".repeat(201);
        for bad in [
            ("title", "   "),
            ("title", long.as_str()),
            ("horizon", "tomorrow"),
            ("due_date", "next week"),
            ("scheduled", "2026-03-12 18:00"),
            ("duration", "0"),
            ("duration", "2000"),
            ("duration", "an hour"),
            ("horizon_date", "2026-13-01"),
        ] {
            assert!(
                parse_edit(&form(&[bad])).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    fn task(f: impl FnOnce(&mut Task)) -> Task {
        let mut t = Task {
            id: 1,
            project_id: None,
            project: None,
            title: "x".into(),
            notes: String::new(),
            due_date: None,
            scheduled_start: None,
            duration_min: None,
            horizon: "today".into(),
            horizon_date: Some("2026-03-10".into()),
            status: "todo".into(),
            done_at: None,
        };
        f(&mut t);
        t
    }

    fn at(d: &str, hh: u32, mm: u32) -> i64 {
        let naive = d
            .parse::<NaiveDate>()
            .unwrap()
            .and_hms_opt(hh, mm, 0)
            .unwrap();
        local_to_utc(naive).timestamp()
    }

    const DAY: &str = "2026-03-10"; // a Tuesday

    #[test]
    fn board_statuses() {
        let date: NaiveDate = DAY.parse().unwrap();
        let now = at(DAY, 10, 0);
        let st = |t: Task| board_status(&t, date, now);
        assert_eq!(
            st(task(|t| {
                t.status = "done".into();
                t.done_at = Some(now)
            })),
            Status::Landed
        );
        assert_eq!(
            st(task(|t| t.due_date = Some("2026-03-09".into()))),
            Status::Delayed
        );
        assert_eq!(
            st(task(|t| t.horizon_date = Some("2026-03-08".into()))),
            Status::Delayed,
            "carried over"
        );
        let sched = |h, m, dur| {
            task(move |t| {
                t.scheduled_start = Some(at(DAY, h, m));
                t.duration_min = dur;
            })
        };
        assert_eq!(
            st(sched(9, 30, Some(60))),
            Status::Boarding,
            "09:30-10:30 at 10:00"
        );
        assert_eq!(
            st(sched(10, 0, Some(30))),
            Status::Boarding,
            "starts exactly now"
        );
        assert_eq!(st(sched(11, 0, Some(30))), Status::OnTime);
        assert_eq!(
            st(sched(8, 0, Some(60))),
            Status::Delayed,
            "time passed, not done"
        );
        assert_eq!(
            st(sched(9, 0, None)),
            Status::Delayed,
            "no duration: late once started"
        );
        assert_eq!(st(task(|_| {})), Status::Ready);
        assert_eq!(
            st(task(|t| {
                t.scheduled_start = Some(at(DAY, 8, 0));
                t.status = "doing".into()
            })),
            Status::InFlight,
            "doing now wins over late"
        );
        assert_eq!(
            st(task(|t| {
                t.horizon = "week".into();
                t.horizon_date = Some("2026-03-09".into())
            })),
            Status::Scheduled
        );
        assert_eq!(
            st(task(|t| {
                t.horizon = "someday".into();
                t.horizon_date = None
            })),
            Status::Standby
        );
    }

    #[test]
    fn board_time_column() {
        let date: NaiveDate = DAY.parse().unwrap();
        let col = |t: Task| board_time(&t, date);
        assert_eq!(
            col(task(|t| t.scheduled_start = Some(at(DAY, 16, 5)))),
            "16:05"
        );
        assert_eq!(
            col(task(|t| t.scheduled_start = Some(at("2026-03-12", 9, 0)))),
            "THU"
        );
        assert_eq!(col(task(|t| t.due_date = Some("2026-03-13".into()))), "FRI");
        assert_eq!(
            col(task(|t| t.due_date = Some("2026-03-20".into()))),
            "MAR 20"
        );
        assert_eq!(
            col(task(|t| {
                t.horizon = "week".into();
                t.horizon_date = Some("2026-03-09".into())
            })),
            "WEEK"
        );
        assert_eq!(
            col(task(|t| {
                t.horizon = "month".into();
                t.horizon_date = Some("2026-04-01".into())
            })),
            "APR"
        );
        assert_eq!(
            col(task(|t| {
                t.horizon = "someday".into();
                t.horizon_date = None
            })),
            "TBA"
        );
        assert_eq!(col(task(|_| {})), "—");
    }

    #[test]
    fn meta_line() {
        let date: NaiveDate = DAY.parse().unwrap();
        let t = task(|t| {
            t.project = Some("calenDAr".into());
            t.due_date = Some("2026-03-20".into());
            t.duration_min = Some(90);
            t.scheduled_start = Some(at("2026-03-12", 16, 0));
        });
        assert_eq!(meta(&t, date), "16:00 · 1 h 30 min · due Mar 20 · calenDAr");
        let t = task(|t| t.scheduled_start = Some(at(DAY, 16, 0)));
        assert_eq!(meta(&t, date), "", "today's time is in the time column");
    }
}
