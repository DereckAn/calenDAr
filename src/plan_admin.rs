//! Plan views (#57): the day's timeline on the phone or laptop, with
//! routine blocks, calendar events and scheduled tasks, plus the day's tasks
//! that have no time yet. Tap a task to set or change its time. The week and
//! month views lay out days and weeks, and move tasks between them. "Plan my
//! day" (#58), week and month (#59) shows the AI's suggested times as drafts to accept, edit or
//! reject. Behind the PIN guard with the rest of /admin.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::{Datelike, Days, Local, NaiveDate, NaiveTime, TimeZone};
use serde::Deserialize;

use crate::{
    AppState,
    admin::{Status, bad_request, board_status, board_time, meta, now, server_error, today},
    ai,
    calendar::{self, local_midnight, local_to_utc},
    page,
    planner::{self, MoveDraft, PlanError, Spread},
    routine,
    tasks::{self, Target, Task, week_start},
    tv::DayRange,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/plan", get(|| async { Redirect::to("/admin/plan/day") }))
        .route("/plan/day", get(day))
        .route("/plan/day/tasks", post(add))
        .route("/plan/day/suggest", post(suggest))
        .route("/plan/tasks/{id}/time", post(set_time))
        .route("/plan/tasks/{id}/reject", post(reject))
        .route("/plan/topics/{id}/time", post(accept_study))
        .route("/plan/topics/{id}/reject", post(reject_study))
        .route("/plan/week", get(week))
        .route("/plan/week/suggest", post(suggest_week))
        .route("/plan/month", get(month))
        .route("/plan/month/suggest", post(suggest_month))
        .route("/plan/tasks/{id}/move", post(move_task))
}

/// One hour on the timeline, in rem.
const HOUR_REM: f32 = 4.0;
/// Short items are drawn at least this long so they can be tapped.
const MIN_DRAWN_MIN: i64 = 20;

fn ymd(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn day_href(d: NaiveDate) -> String {
    format!("/admin/plan/day?date={}", ymd(d))
}

fn week_href(d: NaiveDate) -> String {
    format!("/admin/plan/week?date={}", ymd(week_start(d)))
}

fn month_href(d: NaiveDate) -> String {
    format!("/admin/plan/month?date={}", ymd(first_of_month(d)))
}

fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).expect("day 1 exists")
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Block,
    Event,
    Task,
    /// A time the AI suggested, not accepted yet.
    Draft,
}

/// Something with a time on the day, in minutes from the day's midnight.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub kind: Kind,
    /// Task or block id; 0 for events.
    pub id: i64,
    pub title: String,
    /// Blocks only.
    pub color: String,
    pub start: i64,
    pub end: i64,
    pub done: bool,
    /// Column within its group of overlapping items, and how many there are.
    pub col: usize,
    pub cols: usize,
}

impl Item {
    fn new(kind: Kind, id: i64, title: &str, start: i64, end: i64) -> Self {
        let start = start.clamp(0, 24 * 60);
        Item {
            kind,
            id,
            title: title.to_string(),
            color: String::new(),
            start,
            end: end.clamp(start, 24 * 60),
            done: false,
            col: 0,
            cols: 1,
        }
    }

    /// Where it's drawn ends: at least MIN_DRAWN_MIN after it starts.
    fn drawn_end(&self) -> i64 {
        self.end.max(self.start + MIN_DRAWN_MIN)
    }

    /// Too short to show its time under its name.
    pub fn short(&self) -> bool {
        self.drawn_end() - self.start < 45
    }

    /// "09:00–10:30", or just "09:00" with no length.
    pub fn time(&self) -> String {
        let hm = |m: i64| format!("{:02}:{:02}", m / 60 % 24, m % 60);
        if self.end > self.start {
            format!("{}–{}", hm(self.start), hm(self.end))
        } else {
            hm(self.start)
        }
    }

    /// Inline position on a timeline that starts at minute `from`.
    fn style(&self, from: i64) -> String {
        let rem = |m: i64| m as f32 * HOUR_REM / 60.0;
        let width = 100.0 / self.cols as f32;
        format!(
            "top: {:.2}rem; height: {:.2}rem; left: {:.2}%; width: {:.2}%",
            rem(self.start - from),
            rem(self.drawn_end() - self.start),
            width * self.col as f32,
            width,
        )
    }
}

/// Splits overlapping items into side-by-side columns: each item takes the
/// first free column, and every item in a run of overlaps gets the same
/// number of columns. Sorts `items` by start.
pub fn lay_out(items: &mut [Item]) {
    items.sort_by_key(|i| (i.start, std::cmp::Reverse(i.drawn_end())));
    let mut group_start = 0;
    let mut group_end = i64::MIN;
    let mut col_ends: Vec<i64> = Vec::new();
    for i in 0..items.len() {
        if items[i].start >= group_end {
            for it in &mut items[group_start..i] {
                it.cols = col_ends.len().max(1);
            }
            group_start = i;
            col_ends.clear();
        }
        let col = match col_ends.iter().position(|&end| end <= items[i].start) {
            Some(c) => c,
            None => {
                col_ends.push(0);
                col_ends.len() - 1
            }
        };
        col_ends[col] = items[i].drawn_end();
        items[i].col = col;
        group_end = if i == group_start {
            items[i].drawn_end()
        } else {
            group_end.max(items[i].drawn_end())
        };
    }
    let n = col_ends.len().max(1);
    for it in &mut items[group_start..] {
        it.cols = n;
    }
}

/// The hours shown: DAY_START to DAY_END, stretched to whole hours that
/// fit every item.
pub fn span(day: DayRange, items: &[&Item]) -> (i64, i64) {
    let from = items
        .iter()
        .map(|i| i.start)
        .chain([day.start as i64])
        .min()
        .unwrap_or(0);
    let to = items
        .iter()
        .map(|i| i.drawn_end())
        .chain([day.end as i64])
        .max()
        .unwrap_or(24 * 60);
    (from / 60 * 60, (to + 59) / 60 * 60)
}

struct Placed {
    item: Item,
    style: String,
    href: String,
}

struct Mark {
    label: String,
    top: String,
}

struct ListRow {
    id: i64,
    title: String,
    time: String,
    meta: String,
    status: Status,
}

/// A suggested time to accept (as is or edited) or reject.
struct DraftCard {
    /// The task, or the topic to re-study (#74) with its id made negative.
    id: i64,
    /// Where its form goes: this + "/time" or "/reject".
    action: String,
    title: String,
    time: String,
    duration: i64,
    reason: String,
    meta: String,
}

/// The task picked to set its time.
struct Picked {
    id: i64,
    title: String,
    time: String,
    duration: String,
    scheduled: bool,
}

#[derive(Template)]
#[template(path = "plan_day.html")]
struct DayPage {
    date: String,
    /// "TUE 08 DEC"
    label: String,
    /// "Today", "Tomorrow", "Yesterday" or "".
    relative: &'static str,
    prev: String,
    next: String,
    today_href: Option<String>,
    all_day: Vec<String>,
    marks: Vec<Mark>,
    height: String,
    blocks: Vec<Placed>,
    items: Vec<Placed>,
    now_top: Option<String>,
    unscheduled: Vec<ListRow>,
    picked: Option<Picked>,
    drafts: Vec<DraftCard>,
    /// "Plan my day" is offered: the day isn't over.
    can_plan: bool,
    /// Why "Plan my day" gave no suggestions.
    note: Option<String>,
    week: String,
    month: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct DayQuery {
    date: String,
    task: String,
}

fn parse_date(s: &str) -> Result<NaiveDate, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(today());
    }
    s.parse().map_err(|_| "Date must be YYYY-MM-DD".into())
}

/// Minutes from `date`'s midnight to `ts`.
fn minutes(date: NaiveDate, ts: i64) -> i64 {
    (ts - local_midnight(date).timestamp()).div_euclid(60)
}

async fn day(State(s): State<AppState>, Query(q): Query<DayQuery>) -> Response {
    let Ok(date) = parse_date(&q.date) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    day_view(&s, date, q.task.trim().parse().ok(), None).await
}

async fn day_view(
    s: &AppState,
    date: NaiveDate,
    picked_id: Option<i64>,
    note: Option<String>,
) -> Response {
    let now = now();
    let is_today = date == today();
    let data = async {
        Ok::<_, sqlx::Error>((
            routine::for_weekday(&s.pool, date.weekday()).await?,
            calendar::on(&s.pool, date).await?,
            tasks::scheduled_on(&s.pool, date).await?,
            tasks::unscheduled_on(&s.pool, date, is_today).await?,
            match picked_id {
                Some(id) => tasks::get(&s.pool, id).await?,
                None => None,
            },
            planner::drafts(&s.pool, date, today()).await?,
            planner::study_drafts(&s.pool, date, today(), now).await?,
        ))
    }
    .await;
    let (blocks, events, scheduled, unscheduled, picked, drafts, study) = match data {
        Ok(d) => d,
        Err(e) => return server_error(e),
    };

    let mut block_items: Vec<Item> = blocks
        .iter()
        .filter_map(|b| {
            let (start, end) = b.times_on(date)?;
            let mut it = Item::new(
                Kind::Block,
                b.id,
                &b.name,
                minutes(date, start),
                minutes(date, end),
            );
            it.color = b.color.clone();
            Some(it)
        })
        .collect();
    let all_day = events
        .iter()
        .filter(|e| e.all_day)
        .map(|e| e.title.clone())
        .collect();
    let mut items: Vec<Item> = events
        .iter()
        .filter(|e| !e.all_day)
        .map(|e| {
            Item::new(
                Kind::Event,
                0,
                &e.title,
                minutes(date, e.start),
                minutes(date, e.end),
            )
        })
        .chain(scheduled.iter().filter_map(|t| {
            let start = minutes(date, t.scheduled_start?);
            let mut it = Item::new(
                Kind::Task,
                t.id,
                &t.title,
                start,
                start + t.duration_min.unwrap_or(0),
            );
            it.done = t.status == "done";
            Some(it)
        }))
        .chain(drafts.iter().map(|(d, t)| {
            let start = minutes(date, d.start_at);
            Item::new(Kind::Draft, t.id, &t.title, start, start + d.duration_min)
        }))
        .chain(study.iter().map(|(d, w)| {
            let start = minutes(date, d.start_at);
            let title = planner::restudy_title(&w.topic);
            Item::new(
                Kind::Draft,
                -d.topic_id,
                &title,
                start,
                start + d.duration_min,
            )
        }))
        .collect();
    lay_out(&mut block_items);
    lay_out(&mut items);

    // Today the hours stretch to show where "now" is, early or late.
    let now_min = minutes(date, now);
    let now_mark = is_today.then(|| Item::new(Kind::Event, 0, "", now_min, now_min));
    let (from, to) = span(
        s.day,
        &block_items
            .iter()
            .chain(&items)
            .chain(&now_mark)
            .collect::<Vec<_>>(),
    );
    let rem = |m: i64| format!("{:.2}rem", m as f32 * HOUR_REM / 60.0);
    let here = day_href(date);
    let place = |it: Item| Placed {
        style: it.style(from),
        href: match it.kind {
            Kind::Block => format!("/admin/routine/{}", it.id),
            Kind::Task => format!("{here}&task={}#set", it.id),
            Kind::Draft => format!("#draft-{}", it.id),
            Kind::Event => String::new(),
        },
        item: it,
    };
    let label = date.format("%a %d %b").to_string().to_uppercase();
    let relative = match (date - today()).num_days() {
        0 => "Today",
        1 => "Tomorrow",
        -1 => "Yesterday",
        _ => "",
    };

    let clock = |ts: i64| {
        Local
            .timestamp_opt(ts, 0)
            .single()
            .map_or_else(String::new, |l| l.format("%H:%M").to_string())
    };
    let mut cards: Vec<(i64, DraftCard)> = drafts
        .into_iter()
        .map(|(d, t)| {
            let card = DraftCard {
                id: t.id,
                action: format!("/admin/plan/tasks/{}", t.id),
                time: clock(d.start_at),
                duration: d.duration_min,
                reason: d.reason,
                meta: meta(&t, date),
                title: t.title,
            };
            (d.start_at, card)
        })
        .chain(study.into_iter().map(|(d, w)| {
            let card = DraftCard {
                id: -d.topic_id,
                action: format!("/admin/plan/topics/{}", d.topic_id),
                time: clock(d.start_at),
                duration: d.duration_min,
                reason: d.reason,
                meta: format!("Weak topic · {}% right lately", w.success_rate),
                title: planner::restudy_title(&w.topic),
            };
            (d.start_at, card)
        }))
        .collect();
    cards.sort_by_key(|(start, _)| *start);

    page(DayPage {
        date: ymd(date),
        label,
        relative,
        prev: day_href(date - Days::new(1)),
        next: day_href(date + Days::new(1)),
        today_href: (!is_today).then(|| day_href(today())),
        all_day,
        marks: (from / 60..=to / 60)
            .map(|h| Mark {
                label: format!("{:02}", h % 24),
                top: rem(h * 60 - from),
            })
            .collect(),
        height: rem(to - from),
        blocks: block_items.into_iter().map(place).collect(),
        items: items.into_iter().map(place).collect(),
        now_top: (is_today && (from..=to).contains(&now_min)).then(|| rem(now_min - from)),
        unscheduled: unscheduled
            .iter()
            .map(|t| ListRow {
                id: t.id,
                title: t.title.clone(),
                // "—" says nothing here: every row is on this day.
                time: Some(board_time(t, date))
                    .filter(|t| t != "—")
                    .unwrap_or_default(),
                meta: meta(t, date),
                status: board_status(t, date, now),
            })
            .collect(),
        picked: picked.map(|t| picked_task(t, date)),
        drafts: cards.into_iter().map(|(_, card)| card).collect(),
        can_plan: date >= today(),
        note,
        week: week_href(date),
        month: month_href(date),
    })
    .await
}

fn picked_task(t: Task, date: NaiveDate) -> Picked {
    let local = t
        .scheduled_start
        .and_then(|ts| Local.timestamp_opt(ts, 0).single());
    Picked {
        id: t.id,
        // The time box shows its time only when it's on this day.
        time: local
            .filter(|l| l.date_naive() == date)
            .map_or_else(String::new, |l| l.format("%H:%M").to_string()),
        duration: t.duration_min.unwrap_or(30).to_string(),
        scheduled: local.is_some(),
        title: t.title,
    }
}

// ---------- set a time, add a task ----------

/// Sent by the "set time" and quick-add forms; every field is text.
#[derive(Deserialize, Default)]
#[serde(default)]
pub struct TimeForm {
    date: String,
    title: String,
    time: String,
    duration: String,
    /// "No time" button.
    clear: String,
}

/// A day, an optional start (Unix seconds) and an optional length.
#[derive(Debug, PartialEq)]
pub struct Slot {
    pub date: NaiveDate,
    pub start: Option<i64>,
    pub duration_min: Option<i64>,
}

/// Validates the form at the trust boundary.
pub fn parse_slot(f: &TimeForm) -> Result<Slot, String> {
    let date: NaiveDate = f
        .date
        .trim()
        .parse()
        .map_err(|_| "Date must be YYYY-MM-DD".to_string())?;
    let time = f.time.trim();
    let start = if !f.clear.is_empty() || time.is_empty() {
        None
    } else {
        let t = NaiveTime::parse_from_str(time, "%H:%M")
            .map_err(|_| "Time must be HH:MM".to_string())?;
        Some(local_to_utc(date.and_time(t)).timestamp())
    };
    let duration_min = match f.duration.trim() {
        "" => None,
        d => match d.parse::<i64>() {
            Ok(m) if (1..=24 * 60).contains(&m) => Some(m),
            _ => return Err("Duration must be 1 to 1440 minutes".into()),
        },
    };
    Ok(Slot {
        date,
        start,
        duration_min,
    })
}

async fn set_time(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<TimeForm>,
) -> Response {
    let slot = match parse_slot(&f) {
        Ok(s) => s,
        Err(msg) => return bad_request(&msg),
    };
    match tasks::set_time(&s.pool, id, slot.date, slot.start, slot.duration_min).await {
        Ok(true) => {}
        Ok(false) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return server_error(e),
    }
    // Accepting a suggestion comes through here too; either way it's settled.
    match planner::drop_draft(&s.pool, id).await {
        Ok(()) => Redirect::to(&day_href(slot.date)).into_response(),
        Err(e) => server_error(e),
    }
}

/// Accepts a suggested re-study session (#74): it becomes a task.
async fn accept_study(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<TimeForm>,
) -> Response {
    let slot = match parse_slot(&f) {
        Ok(s) => s,
        Err(msg) => return bad_request(&msg),
    };
    match planner::accept_study(&s.pool, id, &slot, now()).await {
        Ok(()) => Redirect::to(&day_href(slot.date)).into_response(),
        Err(e) => server_error(e),
    }
}

async fn reject_study(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<TimeForm>,
) -> Response {
    let date = match parse_date(&f.date) {
        Ok(d) => d,
        Err(msg) => return bad_request(&msg),
    };
    match planner::reject_study(&s.pool, id).await {
        Ok(()) => Redirect::to(&day_href(date)).into_response(),
        Err(e) => server_error(e),
    }
}

// ---------- plan my day (#58) ----------

/// Asks the AI for the day's times; they show as drafts on the day view.
async fn suggest(State(s): State<AppState>, Form(f): Form<DayQuery>) -> Response {
    let date = match parse_date(&f.date) {
        Ok(d) if d >= today() => d,
        Ok(_) => return bad_request("That day is over"),
        Err(msg) => return bad_request(&msg),
    };
    let planned = planner::plan_day(&s.pool, s.ai.as_deref(), s.day, date, today(), now()).await;
    match planned {
        Ok(()) => Redirect::to(&format!("{}#drafts", day_href(date))).into_response(),
        Err(PlanError::Db(e)) => server_error(e),
        Err(e) => {
            let (status, note) = plan_note(e);
            (status, day_view(&s, date, None, Some(note)).await).into_response()
        }
    }
}

/// Why there are no suggestions, for the page.
fn plan_note(e: PlanError) -> (StatusCode, String) {
    match e {
        PlanError::Nothing(why) => (StatusCode::OK, why.to_string()),
        PlanError::NoKey => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{} to plan with AI.", ai::NO_KEY),
        ),
        PlanError::Ai(e) => {
            eprintln!("planner: {e}");
            (
                StatusCode::BAD_GATEWAY,
                format!("The AI couldn't make a plan: {e}."),
            )
        }
        // Callers answer this one with a server error.
        PlanError::Db(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// "Plan my week": days for the week's tasks, as drafts on the week view.
async fn suggest_week(State(s): State<AppState>, Form(f): Form<DayQuery>) -> Response {
    let monday = match parse_date(&f.date) {
        Ok(d) => week_start(d),
        Err(msg) => return bad_request(&msg),
    };
    match suggest_spread(&s, Spread::Week(monday)).await {
        Ok(()) => Redirect::to(&format!("{}#drafts", week_href(monday))).into_response(),
        Err(Ok((status, note))) => {
            (status, week_view(&s, monday, Some(note)).await).into_response()
        }
        Err(Err(res)) => res,
    }
}

/// "Plan my month": weeks for the month's goals, as drafts on the month view.
async fn suggest_month(State(s): State<AppState>, Form(f): Form<DayQuery>) -> Response {
    let first = match parse_date(&f.date) {
        Ok(d) => first_of_month(d),
        Err(msg) => return bad_request(&msg),
    };
    match suggest_spread(&s, Spread::Month(first)).await {
        Ok(()) => Redirect::to(&format!("{}#drafts", month_href(first))).into_response(),
        Err(Ok((status, note))) => {
            (status, month_view(&s, first, Some(note)).await).into_response()
        }
        Err(Err(res)) => res,
    }
}

/// Fails with a note to show on the page, or with a finished response.
async fn suggest_spread(
    s: &AppState,
    spread: Spread,
) -> Result<(), Result<(StatusCode, String), Response>> {
    if spread.slots(today()).is_empty() {
        return Err(Err(bad_request("That time is over")));
    }
    planner::plan_spread(&s.pool, s.ai.as_deref(), s.day, spread, today(), now())
        .await
        .map_err(|e| match e {
            PlanError::Db(e) => Err(server_error(e)),
            e => Ok(plan_note(e)),
        })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RejectForm {
    date: String,
    /// The week or month view it was rejected on; empty on the day view.
    back: String,
}

async fn reject(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<RejectForm>,
) -> Response {
    let date = match parse_date(&f.date) {
        Ok(d) => d,
        Err(msg) => return bad_request(&msg),
    };
    match planner::drop_draft(&s.pool, id).await {
        Ok(()) if !f.back.is_empty() => Redirect::to(safe_back(&f.back)).into_response(),
        Ok(()) => Redirect::to(&day_href(date)).into_response(),
        Err(e) => server_error(e),
    }
}

async fn add(State(s): State<AppState>, Form(f): Form<TimeForm>) -> Response {
    let title = f.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return bad_request("A task needs a title of up to 200 characters");
    }
    let slot = match parse_slot(&f) {
        Ok(s) => s,
        Err(msg) => return bad_request(&msg),
    };
    match tasks::create_on(
        &s.pool,
        title,
        slot.date,
        slot.start,
        slot.duration_min,
        now(),
    )
    .await
    {
        Ok(_) => Redirect::to(&day_href(slot.date)).into_response(),
        Err(e) => server_error(e),
    }
}

// ---------- week and month ----------

/// A task in a day or week column.
struct Chip {
    id: i64,
    title: String,
    /// "07:00" when it has a time on its day.
    time: String,
    done: bool,
    /// Suggested here, not accepted yet.
    draft: bool,
    meta: String,
    href: String,
}

/// A suggested day or week to accept (as is or another) or reject.
struct MoveCard {
    id: i64,
    title: String,
    meta: String,
    reason: String,
    /// The suggested `MoveOpt` value.
    to: String,
}

/// A choice in a task's "Move…" menu: `value` is what `parse_target` reads.
struct MoveOpt {
    value: String,
    label: String,
}

struct DayCol {
    /// "MON"
    weekday: String,
    /// "07"
    num: String,
    is_today: bool,
    href: String,
    chips: Vec<Chip>,
}

#[derive(Template)]
#[template(path = "plan_week.html")]
struct WeekPage {
    /// "WEEK 50"
    label: String,
    /// "DEC 7 – 13"
    range: String,
    prev: String,
    next: String,
    this_week: Option<String>,
    day: String,
    month: String,
    back: String,
    days: Vec<DayCol>,
    unplaced: Vec<ListRow>,
    options: Vec<MoveOpt>,
    /// The week's Monday, for "Plan my week".
    date: String,
    drafts: Vec<MoveCard>,
    can_plan: bool,
    note: Option<String>,
}

struct WeekRow {
    label: String,
    range: String,
    href: String,
    current: bool,
    chips: Vec<Chip>,
    /// Open tasks already on one of its days.
    on_days: usize,
}

#[derive(Template)]
#[template(path = "plan_month.html")]
struct MonthPage {
    /// "DECEMBER 2026"
    label: String,
    prev: String,
    next: String,
    this_month: Option<String>,
    day: String,
    week: String,
    back: String,
    weeks: Vec<WeekRow>,
    unplaced: Vec<ListRow>,
    options: Vec<MoveOpt>,
    /// The month's first day, for "Plan my month".
    date: String,
    drafts: Vec<MoveCard>,
    can_plan: bool,
    note: Option<String>,
}

/// "DEC 7 – 13", or "NOV 30 – DEC 6" across months.
fn range_label(monday: NaiveDate) -> String {
    let sunday = monday + Days::new(6);
    let up = |d: NaiveDate, f: &str| d.format(f).to_string().to_uppercase();
    if monday.month() == sunday.month() {
        format!("{} – {}", up(monday, "%b %-d"), sunday.day())
    } else {
        format!("{} – {}", up(monday, "%b %-d"), up(sunday, "%b %-d"))
    }
}

fn week_label(monday: NaiveDate) -> String {
    format!("WEEK {}", monday.iso_week().week())
}

/// The Mondays of every week that has a day in `first`'s month.
pub fn weeks_of_month(first: NaiveDate) -> Vec<NaiveDate> {
    let last = first_of_month(first + Days::new(31)) - Days::new(1);
    let mut mondays = vec![week_start(first)];
    while let Some(&m) = mondays.last().filter(|m| **m + Days::new(7) <= last) {
        mondays.push(m + Days::new(7));
    }
    mondays
}

/// Reads a "Move…" choice: "day:2026-12-08", "week:2026-12-07" or
/// "month:2026-12-01" (any date inside the week or month).
pub fn parse_target(s: &str) -> Result<Target, String> {
    let (kind, date) = s.trim().split_once(':').ok_or("Pick where to move it")?;
    let date: NaiveDate = date
        .parse()
        .map_err(|_| "Date must be YYYY-MM-DD".to_string())?;
    match kind {
        "day" => Ok(Target::Day(date)),
        "week" => Ok(Target::Week(date)),
        "month" => Ok(Target::Month(date)),
        _ => Err("Pick where to move it".into()),
    }
}

/// Where to go after a move: only back to a plan page.
fn safe_back(back: &str) -> &str {
    if back.starts_with("/admin/plan/") && !back.contains("//") {
        back
    } else {
        "/admin/plan/week"
    }
}

fn list_rows(tasks: &[Task], now: i64) -> Vec<ListRow> {
    let date = today();
    tasks
        .iter()
        .map(|t| ListRow {
            id: t.id,
            title: t.title.clone(),
            time: board_time(t, date),
            meta: meta(t, date),
            status: board_status(t, date, now),
        })
        .collect()
}

fn chip(t: &Task, href: String) -> Chip {
    Chip {
        id: t.id,
        title: t.title.clone(),
        time: t
            .scheduled_start
            .and_then(|ts| Local.timestamp_opt(ts, 0).single())
            .map_or_else(String::new, |l| l.format("%H:%M").to_string()),
        done: t.status == "done",
        draft: false,
        meta: t.project.clone().unwrap_or_default(),
        href,
    }
}

/// The drafts for `date`, as dashed chips that link to their cards.
fn draft_chips(drafts: &[(MoveDraft, Task)], date: NaiveDate) -> impl Iterator<Item = Chip> {
    drafts
        .iter()
        .filter(move |(d, _)| d.date == date)
        .map(|(_, t)| Chip {
            draft: true,
            ..chip(t, format!("#draft-{}", t.id))
        })
}

/// `kind` is "day" or "week", as `parse_target` reads it.
fn move_cards(drafts: Vec<(MoveDraft, Task)>, kind: &str) -> Vec<MoveCard> {
    drafts
        .into_iter()
        .map(|(d, t)| MoveCard {
            id: t.id,
            meta: meta(&t, today()),
            title: t.title,
            reason: d.reason,
            to: format!("{kind}:{}", ymd(d.date)),
        })
        .collect()
}

async fn week(State(s): State<AppState>, Query(q): Query<DayQuery>) -> Response {
    let Ok(date) = parse_date(&q.date) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    week_view(&s, week_start(date), None).await
}

async fn week_view(s: &AppState, monday: NaiveDate, note: Option<String>) -> Response {
    let spread = Spread::Week(monday);
    let sunday = monday + Days::new(6);
    let is_this_week = monday == week_start(today());
    let data = async {
        let unplaced = spread.waiting(&s.pool, today()).await?;
        Ok::<_, sqlx::Error>((
            tasks::on_days(&s.pool, monday, sunday).await?,
            planner::move_drafts(&s.pool, spread, &unplaced, today()).await?,
            unplaced,
        ))
    }
    .await;
    let (on_days, drafts, unplaced) = match data {
        Ok(d) => d,
        Err(e) => return server_error(e),
    };

    let days = (0..7)
        .map(|i| monday + Days::new(i))
        .map(|d| DayCol {
            weekday: d.format("%a").to_string().to_uppercase(),
            num: d.format("%d").to_string(),
            is_today: d == today(),
            href: day_href(d),
            chips: on_days
                .iter()
                .filter(|t| t.horizon_date.as_deref() == Some(ymd(d).as_str()))
                .map(|t| chip(t, format!("{}&task={}#set", day_href(d), t.id)))
                .chain(draft_chips(&drafts, d))
                .collect(),
        })
        .collect();
    let mut options: Vec<MoveOpt> = (0..7)
        .map(|i| monday + Days::new(i))
        .map(|d| MoveOpt {
            value: format!("day:{}", ymd(d)),
            label: d.format("%a %d").to_string(),
        })
        .collect();
    options.push(MoveOpt {
        value: format!("week:{}", ymd(monday)),
        label: "This week, no day".into(),
    });
    options.push(MoveOpt {
        value: format!("week:{}", ymd(monday + Days::new(7))),
        label: "Next week".into(),
    });
    options.push(MoveOpt {
        value: format!("month:{}", ymd(monday)),
        label: "This month, no week".into(),
    });

    page(WeekPage {
        label: week_label(monday),
        range: range_label(monday),
        prev: week_href(monday - Days::new(7)),
        next: week_href(monday + Days::new(7)),
        this_week: (!is_this_week).then(|| week_href(today())),
        day: day_href(if is_this_week { today() } else { monday }),
        month: month_href(monday),
        back: week_href(monday),
        days,
        unplaced: list_rows(&unplaced, now()),
        options,
        date: ymd(monday),
        drafts: move_cards(drafts, "day"),
        can_plan: !spread.slots(today()).is_empty(),
        note,
    })
    .await
}

async fn month(State(s): State<AppState>, Query(q): Query<DayQuery>) -> Response {
    let Ok(date) = parse_date(&q.date) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    month_view(&s, first_of_month(date), None).await
}

async fn month_view(s: &AppState, first: NaiveDate, note: Option<String>) -> Response {
    let spread = Spread::Month(first);
    let mondays = weeks_of_month(first);
    let (from, to) = (mondays[0], *mondays.last().expect("a month has weeks"));
    let is_this_month = first == first_of_month(today());
    let data = async {
        let unplaced = spread.waiting(&s.pool, today()).await?;
        Ok::<_, sqlx::Error>((
            tasks::in_weeks(&s.pool, from, to).await?,
            tasks::on_days(&s.pool, from, to + Days::new(6)).await?,
            planner::move_drafts(&s.pool, spread, &unplaced, today()).await?,
            unplaced,
        ))
    }
    .await;
    let (in_weeks, on_days, drafts, unplaced) = match data {
        Ok(d) => d,
        Err(e) => return server_error(e),
    };

    let this_monday = week_start(today());
    let weeks = mondays
        .iter()
        .map(|&m| {
            let monday = ymd(m);
            let sunday = ymd(m + Days::new(6));
            WeekRow {
                label: week_label(m),
                range: range_label(m),
                href: week_href(m),
                current: m == this_monday,
                chips: in_weeks
                    .iter()
                    .filter(|t| t.horizon_date.as_deref() == Some(monday.as_str()))
                    .map(|t| chip(t, format!("/admin/tasks/{}", t.id)))
                    .chain(draft_chips(&drafts, m))
                    .collect(),
                on_days: on_days
                    .iter()
                    .filter(|t| t.status != "done")
                    .filter(|t| {
                        t.horizon_date
                            .as_deref()
                            .is_some_and(|d| d >= monday.as_str() && d <= sunday.as_str())
                    })
                    .count(),
            }
        })
        .collect();
    let mut options: Vec<MoveOpt> = mondays
        .iter()
        .map(|&m| MoveOpt {
            value: format!("week:{}", ymd(m)),
            label: format!("Week {} · {}", m.iso_week().week(), m.format("%b %-d")),
        })
        .collect();
    options.push(MoveOpt {
        value: format!("month:{}", ymd(first)),
        label: "This month, no week".into(),
    });
    let next_first = first_of_month(first + Days::new(31));
    options.push(MoveOpt {
        value: format!("month:{}", ymd(next_first)),
        label: "Next month".into(),
    });

    page(MonthPage {
        label: first.format("%B %Y").to_string().to_uppercase(),
        prev: month_href(first - Days::new(1)),
        next: month_href(next_first),
        this_month: (!is_this_month).then(|| month_href(today())),
        day: day_href(if is_this_month { today() } else { first }),
        week: week_href(if is_this_month { today() } else { first }),
        back: month_href(first),
        weeks,
        unplaced: list_rows(&unplaced, now()),
        options,
        date: ymd(first),
        drafts: move_cards(drafts, "week"),
        can_plan: !spread.slots(today()).is_empty(),
        note,
    })
    .await
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct MoveForm {
    to: String,
    back: String,
}

async fn move_task(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<MoveForm>,
) -> Response {
    let target = match parse_target(&f.to) {
        Ok(t) => t,
        Err(msg) => return bad_request(&msg),
    };
    match tasks::move_to(&s.pool, id, target).await {
        Ok(true) => {}
        Ok(false) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return server_error(e),
    }
    // Accepting a suggestion comes through here too; either way it's settled.
    match planner::drop_draft(&s.pool, id).await {
        Ok(()) => Redirect::to(safe_back(&f.back)).into_response(),
        Err(e) => server_error(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(start: i64, end: i64) -> Item {
        Item::new(Kind::Task, start, "x", start, end)
    }

    fn cols(items: &[Item]) -> Vec<(i64, usize, usize)> {
        items.iter().map(|i| (i.start, i.col, i.cols)).collect()
    }

    #[test]
    fn overlapping_items_share_the_width() {
        // 09:00-10:00 and 09:30-10:30 overlap; 10:30-11:00 is alone;
        // 12:00-14:00 holds 12:00-12:30 and 13:00-13:30 side by side.
        let mut v = vec![
            item(570, 630),
            item(540, 600),
            item(630, 660),
            item(720, 840),
            item(780, 810),
            item(720, 750),
        ];
        lay_out(&mut v);
        assert_eq!(
            cols(&v),
            [
                (540, 0, 2),
                (570, 1, 2),
                (630, 0, 1),
                (720, 0, 2),
                (720, 1, 2),
                (780, 1, 2),
            ]
        );
        let mut empty: Vec<Item> = vec![];
        lay_out(&mut empty);
    }

    #[test]
    fn short_items_are_drawn_tall_enough_to_tap() {
        // A 5-minute task is drawn 20 minutes long, so the next one at
        // +10 minutes sits beside it, not under it.
        let mut v = vec![item(600, 605), item(610, 640)];
        lay_out(&mut v);
        assert_eq!(cols(&v), [(600, 0, 2), (610, 1, 2)]);
        assert_eq!(
            v[0].style(540),
            "top: 4.00rem; height: 1.33rem; left: 0.00%; width: 50.00%"
        );
        assert_eq!(
            v[1].style(540),
            "top: 4.67rem; height: 2.00rem; left: 50.00%; width: 50.00%"
        );
        assert_eq!(v[1].time(), "10:10–10:40");
        assert_eq!(item(600, 600).time(), "10:00");
    }

    #[test]
    fn span_fits_the_day_and_every_item() {
        let day = DayRange::parse("06:00", "23:00").unwrap();
        assert_eq!(span(day, &[]), (360, 1380));
        let early = item(5 * 60 + 30, 6 * 60);
        let late = item(23 * 60 + 10, 23 * 60 + 50);
        assert_eq!(span(day, &[&early, &late]), (300, 1440));
        assert_eq!(item(-30, 30).start, 0, "clipped to the day");
    }

    fn form(date: &str, time: &str, duration: &str) -> TimeForm {
        TimeForm {
            date: date.into(),
            time: time.into(),
            duration: duration.into(),
            ..Default::default()
        }
    }

    #[test]
    fn parse_slot_checks_the_form() {
        let d: NaiveDate = "2026-03-10".parse().unwrap();
        let at9 = local_to_utc(d.and_hms_opt(9, 0, 0).unwrap()).timestamp();
        assert_eq!(
            parse_slot(&form("2026-03-10", "09:00", "45")),
            Ok(Slot {
                date: d,
                start: Some(at9),
                duration_min: Some(45)
            })
        );
        assert_eq!(
            parse_slot(&form("2026-03-10", "", "")),
            Ok(Slot {
                date: d,
                start: None,
                duration_min: None
            })
        );
        let mut clear = form("2026-03-10", "09:00", "45");
        clear.clear = "1".into();
        assert_eq!(parse_slot(&clear).unwrap().start, None, "No time wins");
        for bad in [
            form("", "09:00", ""),
            form("2026-02-30", "", ""),
            form("2026-03-10", "9am", ""),
            form("2026-03-10", "25:00", ""),
            form("2026-03-10", "", "0"),
            form("2026-03-10", "", "1441"),
            form("2026-03-10", "", "an hour"),
        ] {
            assert!(
                parse_slot(&bad).is_err(),
                "{:?}",
                (bad.date, bad.time, bad.duration)
            );
        }
    }

    #[test]
    fn weeks_of_a_month() {
        // December 2026 starts on a Tuesday and ends on a Thursday.
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        let m: Vec<_> = weeks_of_month(d("2026-12-01"))
            .into_iter()
            .map(ymd)
            .collect();
        assert_eq!(
            m,
            [
                "2026-11-30",
                "2026-12-07",
                "2026-12-14",
                "2026-12-21",
                "2026-12-28"
            ]
        );
        // February 2027 starts on a Monday and has exactly 4 weeks.
        assert_eq!(weeks_of_month(d("2027-02-01")).len(), 4);
        assert_eq!(range_label(d("2026-12-07")), "DEC 7 – 13");
        assert_eq!(range_label(d("2026-11-30")), "NOV 30 – DEC 6");
        assert_eq!(week_label(d("2026-12-07")), "WEEK 50");
    }

    #[test]
    fn move_targets_and_back_links() {
        let d = |s: &str| s.parse::<NaiveDate>().unwrap();
        assert_eq!(
            parse_target("day:2026-12-08"),
            Ok(Target::Day(d("2026-12-08")))
        );
        assert_eq!(
            parse_target("week:2026-12-10"),
            Ok(Target::Week(d("2026-12-10")))
        );
        assert_eq!(
            parse_target("month:2026-12-01"),
            Ok(Target::Month(d("2026-12-01")))
        );
        for bad in [
            "",
            "day",
            "day:tomorrow",
            "year:2026-01-01",
            "day:2026-02-30",
        ] {
            assert!(parse_target(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            safe_back("/admin/plan/month?date=2026-12-01"),
            "/admin/plan/month?date=2026-12-01"
        );
        for evil in [
            "https://evil.example",
            "//evil.example",
            "/admin/plan//evil",
            "/admin/tasks/1",
        ] {
            assert_eq!(safe_back(evil), "/admin/plan/week", "{evil:?}");
        }
    }
}
