//! Plan views (#57): the day's timeline on the phone or laptop, with
//! routine blocks, calendar events and scheduled tasks, plus the day's tasks
//! that have no time yet. Tap a task to set or change its time. Behind the
//! PIN guard with the rest of /admin.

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
    calendar::{self, local_midnight, local_to_utc},
    page, routine,
    tasks::{self, Task},
    tv::DayRange,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/plan", get(|| async { Redirect::to("/admin/plan/day") }))
        .route("/plan/day", get(day))
        .route("/plan/day/tasks", post(add))
        .route("/plan/tasks/{id}/time", post(set_time))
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Block,
    Event,
    Task,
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
    let picked_id: Option<i64> = q.task.trim().parse().ok();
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
        ))
    }
    .await;
    let (blocks, events, scheduled, unscheduled, picked) = match data {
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
        Ok(true) => Redirect::to(&day_href(slot.date)).into_response(),
        Ok(false) => StatusCode::NOT_FOUND.into_response(),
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
}
