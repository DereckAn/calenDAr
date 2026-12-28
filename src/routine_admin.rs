//! Phone pages for the weekly routine (#37): add, edit and delete blocks;
//! today's page per block (#39): start, skip and "What did you do / learn?".
//! Behind the PIN guard with the rest of /admin.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::NaiveTime;
use serde::Deserialize;

use crate::{
    AppState,
    admin::{Status, bad_request, now, server_error, today},
    page,
    routine::{self, Block, DAYS, Edit},
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/routine", get(list).post(create))
        .route("/routine/new", get(new_form))
        .route("/routine/example", post(example))
        .route("/routine/{id}", get(edit_form).post(save))
        .route("/routine/{id}/delete", post(delete))
        .route("/blocks/{id}", get(day_page))
        .route("/blocks/{id}/start", post(start))
        .route("/blocks/{id}/skip", post(skip))
        .route("/blocks/{id}/unskip", post(unskip))
        .route("/blocks/{id}/note", post(note))
}

fn to_admin() -> Response {
    Redirect::to("/admin").into_response()
}

fn back() -> Response {
    Redirect::to("/admin/routine").into_response()
}

// ---------- list ----------

#[derive(Template)]
#[template(path = "routine.html")]
struct ListPage {
    blocks: Vec<Block>,
    overlaps: Vec<String>,
}

async fn list(State(s): State<AppState>) -> Response {
    match routine::all(&s.pool).await {
        Ok(blocks) => {
            let overlaps = routine::overlaps(&blocks);
            page(ListPage { blocks, overlaps }).await
        }
        Err(e) => server_error(e),
    }
}

async fn example(State(s): State<AppState>) -> Response {
    match routine::add_example(&s.pool, now()).await {
        Ok(_) => back(),
        Err(e) => server_error(e),
    }
}

// ---------- add / edit ----------

/// One weekday checkbox on the form.
struct Day {
    code: &'static str,
    label: &'static str,
    on: bool,
}

#[derive(Template)]
#[template(path = "routine_edit.html")]
struct EditPage {
    /// None for a new block.
    id: Option<i64>,
    name: String,
    color: String,
    start_time: String,
    duration: String,
    days: Vec<Day>,
    project_id: Option<i64>,
    projects: Vec<(i64, String)>,
    active: bool,
}

const LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn days(on: impl Fn(&str) -> bool) -> Vec<Day> {
    DAYS.iter()
        .zip(LABELS)
        .map(|(&code, label)| Day {
            code,
            label,
            on: on(code),
        })
        .collect()
}

async fn new_form(State(s): State<AppState>) -> Response {
    let projects = match routine::projects(&s.pool).await {
        Ok(p) => p,
        Err(e) => return server_error(e),
    };
    page(EditPage {
        id: None,
        name: String::new(),
        color: "#ffb000".into(),
        start_time: String::new(),
        duration: "60".into(),
        days: days(|d| !matches!(d, "sat" | "sun")),
        project_id: None,
        projects,
        active: true,
    })
    .await
}

async fn edit_form(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    let (block, projects) = match (
        routine::get(&s.pool, id).await,
        routine::projects(&s.pool).await,
    ) {
        (Ok(Some(b)), Ok(p)) => (b, p),
        (Ok(None), _) => return StatusCode::NOT_FOUND.into_response(),
        (Err(e), _) | (_, Err(e)) => return server_error(e),
    };
    page(EditPage {
        id: Some(id),
        days: days(|d| block.on(d)),
        name: block.name,
        color: block.color,
        start_time: block.start_time,
        duration: block.duration_min.to_string(),
        project_id: block.project_id,
        projects,
        active: block.active,
    })
    .await
}

/// The form as sent by the browser. A ticked checkbox arrives as "on", an
/// unticked one not at all.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct BlockForm {
    name: String,
    color: String,
    start_time: String,
    duration: String,
    project: String,
    active: Option<String>,
    mon: Option<String>,
    tue: Option<String>,
    wed: Option<String>,
    thu: Option<String>,
    fri: Option<String>,
    sat: Option<String>,
    sun: Option<String>,
}

const MAX_NAME: usize = 80;

/// A color as `<input type="color">` sends it, lowercased.
pub fn hex_color(raw: &str) -> Result<String, String> {
    let color = raw.trim().to_ascii_lowercase();
    match color.strip_prefix('#') {
        Some(h) if h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit()) => Ok(color),
        _ => Err("Color must look like #ffb000".into()),
    }
}

/// Validates the form at the trust boundary. `projects` are the ids a block
/// may link to.
pub fn parse(f: &BlockForm, projects: &[(i64, String)]) -> Result<Edit, String> {
    let name = f.name.trim().to_string();
    if name.is_empty() || name.chars().count() > MAX_NAME {
        return Err("A block needs a name of up to 80 characters".into());
    }
    let color = hex_color(&f.color)?;
    let ticks = [&f.mon, &f.tue, &f.wed, &f.thu, &f.fri, &f.sat, &f.sun];
    let weekdays: Vec<&str> = DAYS
        .iter()
        .zip(ticks)
        .filter(|(_, t)| t.is_some())
        .map(|(d, _)| *d)
        .collect();
    if weekdays.is_empty() {
        return Err("Pick at least one day".into());
    }
    let start = NaiveTime::parse_from_str(f.start_time.trim(), "%H:%M")
        .map_err(|_| "Start must be a time like 07:30".to_string())?;
    let duration_min = match f.duration.trim().parse::<i64>() {
        Ok(m) if (1..=24 * 60).contains(&m) => m,
        _ => return Err("Length must be 1 to 1440 minutes".into()),
    };
    let project_id = match f.project.trim() {
        "" => None,
        p => match p.parse::<i64>() {
            Ok(id) if projects.iter().any(|(pid, _)| *pid == id) => Some(id),
            _ => return Err("Unknown project".into()),
        },
    };
    Ok(Edit {
        name,
        color,
        weekdays: weekdays.join(","),
        start_time: start.format("%H:%M").to_string(),
        duration_min,
        project_id,
        active: f.active.is_some(),
    })
}

async fn parsed(s: &AppState, f: &BlockForm) -> Result<Edit, Response> {
    let projects = routine::projects(&s.pool).await.map_err(server_error)?;
    parse(f, &projects).map_err(|msg| bad_request(&msg))
}

async fn create(State(s): State<AppState>, Form(f): Form<BlockForm>) -> Response {
    let edit = match parsed(&s, &f).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    match routine::create(&s.pool, &edit, now()).await {
        Ok(_) => back(),
        Err(e) => server_error(e),
    }
}

async fn save(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<BlockForm>,
) -> Response {
    let edit = match parsed(&s, &f).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    match routine::update(&s.pool, id, &edit).await {
        Ok(true) => back(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

async fn delete(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match routine::delete(&s.pool, id).await {
        Ok(true) => back(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

// ---------- today's block (#39) ----------

#[derive(Template)]
#[template(path = "block_day.html")]
struct DayPage {
    id: i64,
    name: String,
    color: String,
    active: bool,
    /// On today's routine: its times and status.
    today: Option<(String, Status)>,
    project: Option<String>,
    logged: String,
    running: bool,
    skipped: bool,
    /// Ask "What did you do / learn?" first thing.
    ask: bool,
    notes: Vec<String>,
}

async fn day_page(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    let (date, now) = (today(), now());
    let loaded = async {
        let Some(block) = routine::get(&s.pool, id).await? else {
            return Ok(None);
        };
        let day = routine::day(&s.pool, date, now).await?;
        let notes = routine::notes(&s.pool, id, date).await?;
        let doing = crate::tasks::doing(&s.pool).await?;
        Ok(Some((
            block,
            day.into_iter().find(|d| d.block.id == id),
            notes,
            doing,
        )))
    }
    .await;
    let (block, day, notes, doing) = match loaded {
        Ok(Some(x)) => x,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return server_error(e),
    };
    let running = doing.is_some_and(|d| d.block_id == Some(id));
    page(DayPage {
        id,
        today: day.as_ref().map(|d| {
            (
                format!("{}–{}", block.start_time, block.end_time()),
                d.status(now),
            )
        }),
        logged: day.as_ref().map(|d| d.logged_label()).unwrap_or_default(),
        skipped: day.as_ref().is_some_and(|d| d.skipped),
        ask: !running && day.as_ref().is_none_or(|d| d.needs_note(now)),
        running,
        notes,
        name: block.name,
        color: block.color,
        active: block.active,
        project: block.project,
    })
    .await
}

fn to_block(id: i64) -> Response {
    Redirect::to(&format!("/admin/blocks/{id}")).into_response()
}

async fn start(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match routine::start(&s.pool, id, today(), now()).await {
        Ok(true) => to_admin(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

async fn set_skipped(s: &AppState, id: i64, skipped: bool) -> Response {
    match routine::set_skipped(&s.pool, id, today(), skipped, now()).await {
        Ok(true) => to_admin(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => server_error(e),
    }
}

async fn skip(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    set_skipped(&s, id, true).await
}

async fn unskip(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    set_skipped(&s, id, false).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct NoteForm {
    pub text: String,
}

pub const MAX_NOTE: usize = 2000;

/// A note's text, trimmed; None when empty, Err when too long.
pub fn note_text(f: &NoteForm) -> Result<Option<&str>, Response> {
    let text = f.text.trim();
    if text.chars().count() > MAX_NOTE {
        return Err(bad_request("A note can be up to 2000 characters"));
    }
    Ok(Some(text).filter(|t| !t.is_empty()))
}

async fn note(State(s): State<AppState>, Path(id): Path<i64>, Form(f): Form<NoteForm>) -> Response {
    let text = match note_text(&f) {
        Ok(Some(t)) => t,
        Ok(None) => return bad_request("Write what you did or learned"),
        Err(r) => return r,
    };
    match routine::get(&s.pool, id).await {
        Ok(Some(_)) => {}
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return server_error(e),
    }
    match routine::add_note(&s.pool, today(), Some(id), None, text, now()).await {
        Ok(()) => to_admin(),
        Err(e) => server_error(e),
    }
}

/// Where Stop goes: a stopped block asks for its note (#39).
pub fn after_stop(stopped: Option<crate::tasks::Doing>) -> Response {
    match stopped.and_then(|d| d.block_id) {
        Some(id) => to_block(id),
        None => to_admin(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> BlockForm {
        BlockForm {
            name: " Gym ".into(),
            color: "#FFB000".into(),
            start_time: "07:30".into(),
            duration: "90".into(),
            active: Some("on".into()),
            mon: Some("on".into()),
            wed: Some("on".into()),
            fri: Some("on".into()),
            ..Default::default()
        }
    }

    #[test]
    fn parse_accepts_good_input() {
        let projects = [(3, "calenDAr".to_string())];
        let e = parse(&form(), &projects).unwrap();
        assert_eq!(
            e,
            Edit {
                name: "Gym".into(),
                color: "#ffb000".into(),
                weekdays: "mon,wed,fri".into(),
                start_time: "07:30".into(),
                duration_min: 90,
                project_id: None,
                active: true,
            }
        );
        let f = BlockForm {
            project: "3".into(),
            active: None,
            ..form()
        };
        let e = parse(&f, &projects).unwrap();
        assert_eq!((e.project_id, e.active), (Some(3), false));
    }

    #[test]
    fn parse_rejects_bad_input() {
        let projects = [(3, "calenDAr".to_string())];
        let long = "x".repeat(81);
        let bad = [
            BlockForm {
                name: "  ".into(),
                ..form()
            },
            BlockForm {
                name: long,
                ..form()
            },
            BlockForm {
                color: "amber".into(),
                ..form()
            },
            BlockForm {
                color: "#ffb00g".into(),
                ..form()
            },
            BlockForm {
                mon: None,
                wed: None,
                fri: None,
                ..form()
            },
            BlockForm {
                start_time: "7.30".into(),
                ..form()
            },
            BlockForm {
                start_time: "24:00".into(),
                ..form()
            },
            BlockForm {
                duration: "0".into(),
                ..form()
            },
            BlockForm {
                duration: "1441".into(),
                ..form()
            },
            BlockForm {
                project: "4".into(),
                ..form()
            },
        ];
        for (i, f) in bad.iter().enumerate() {
            assert!(parse(f, &projects).is_err(), "case {i} should be rejected");
        }
    }
}
