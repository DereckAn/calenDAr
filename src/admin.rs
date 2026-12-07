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
    page,
    tasks::{self, Edit, HORIZONS, Task},
};

pub fn routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/", get(list))
        .route("/tasks", post(quick_add))
        .route("/tasks/{id}", get(edit_form).post(save))
        .route("/tasks/{id}/toggle", post(toggle))
        .route("/tasks/{id}/delete", post(delete))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn_with_state(state, auth::require_admin))
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn server_error(e: sqlx::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response()
}

fn bad_request(msg: &str) -> Response {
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

struct Row {
    id: i64,
    title: String,
    done: bool,
    overdue: bool,
    meta: String,
}

struct Group {
    title: &'static str,
    rows: Vec<Row>,
}

#[derive(Template)]
#[template(path = "admin.html")]
struct ListPage {
    horizons: [(&'static str, &'static str); 4],
    groups: Vec<Group>,
    empty: bool,
}

fn hhmm(ts: i64, with_day: bool) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map_or_else(String::new, |t| {
            t.format(if with_day { "%a %H:%M" } else { "%H:%M" })
                .to_string()
        })
}

/// "16:00 · 1 h · due Mar 20 · calenDAr"
fn meta(t: &Task, with_day: bool) -> String {
    let mut parts = Vec::new();
    if let Some(ts) = t.scheduled_start {
        parts.push(hhmm(ts, with_day));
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

fn rows(tasks: Vec<Task>, date: NaiveDate, with_day: bool) -> Vec<Row> {
    tasks
        .into_iter()
        .map(|t| Row {
            id: t.id,
            done: t.status == "done",
            overdue: t.is_overdue(date),
            meta: meta(&t, with_day),
            title: t.title,
        })
        .collect()
}

async fn list(State(s): State<AppState>) -> Response {
    let date = today();
    let result: sqlx::Result<Vec<Group>> = async {
        Ok(vec![
            Group {
                title: "Today",
                rows: rows(tasks::today(&s.pool, date).await?, date, false),
            },
            Group {
                title: "Upcoming",
                rows: rows(tasks::upcoming(&s.pool, date).await?, date, true),
            },
            Group {
                title: "This week",
                rows: rows(tasks::open_in(&s.pool, "week", date).await?, date, false),
            },
            Group {
                title: "This month",
                rows: rows(tasks::open_in(&s.pool, "month", date).await?, date, false),
            },
            Group {
                title: "Someday",
                rows: rows(tasks::open_in(&s.pool, "someday", date).await?, date, false),
            },
        ])
    }
    .await;
    match result {
        Ok(groups) => {
            let empty = groups.iter().all(|g| g.rows.is_empty());
            page(ListPage {
                horizons: HORIZONS,
                groups,
                empty,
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

async fn toggle(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match tasks::toggle_done(&s.pool, id, now()).await {
        Ok(true) => back_to_list(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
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

    #[test]
    fn meta_line() {
        let t = Task {
            id: 1,
            project_id: Some(1),
            project: Some("calenDAr".into()),
            title: "x".into(),
            notes: String::new(),
            due_date: Some("2026-03-20".into()),
            scheduled_start: None,
            duration_min: Some(90),
            horizon: "week".into(),
            horizon_date: Some("2026-03-09".into()),
            status: "todo".into(),
            done_at: None,
        };
        assert_eq!(meta(&t, false), "1 h 30 min · due Mar 20 · calenDAr");
    }
}
