//! The TV screen as a departures board (#71): split-flap clock, a row per
//! event or task with a live status, a thin day strip, what I'm doing now
//! with its timer (#25), today's routine blocks (#38), projects and the
//! study card.

use askama::Template;
use chrono::{Local, NaiveDate, TimeZone};

use crate::admin::{Status, board_status, board_time};
use crate::calendar::{Event, local_midnight};
use crate::review::Review;
use crate::routine;
use crate::srs::Shown;
use crate::tasks::{Doing, Progress, Task};

/// The part of the day the strip shows, in minutes after midnight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DayRange {
    pub start: u32,
    pub end: u32,
}

/// A full hour on the strip, `pct` from the left (0–100).
#[derive(Debug, PartialEq)]
pub struct HourMark {
    pub label: String,
    pub pct: f32,
}

impl DayRange {
    /// From `DAY_START` / `DAY_END` values like "06:00" and "23:00".
    pub fn parse(start: &str, end: &str) -> Result<Self, String> {
        let (start, end) = (parse_hhmm(start)?, parse_hhmm(end)?);
        if end <= start {
            return Err("DAY_END must be later than DAY_START".into());
        }
        Ok(Self { start, end })
    }

    /// One mark per full hour inside the range, labelled "06".
    pub fn hour_marks(&self) -> Vec<HourMark> {
        let span = (self.end - self.start) as f32;
        (self.start.div_ceil(60)..=self.end / 60)
            .map(|h| HourMark {
                label: format!("{h:02}"),
                pct: (h * 60 - self.start) as f32 * 100.0 / span,
            })
            .collect()
    }
}

/// When the TV page is dim and when it's black (#32), in minutes after
/// midnight. Either may cross midnight; the same time twice means never.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Night {
    pub dim_from: u32,
    pub dim_to: u32,
    pub on: u32,
    pub off: u32,
}

impl Night {
    /// From `TV_DIM_FROM`, `TV_DIM_TO`, `TV_ON` and `TV_OFF`.
    pub fn parse(dim_from: &str, dim_to: &str, on: &str, off: &str) -> Result<Self, String> {
        let time = |name: &str, v: &str| parse_hhmm(v).map_err(|e| format!("{name}: {e}"));
        Ok(Self {
            dim_from: time("TV_DIM_FROM", dim_from)?,
            dim_to: time("TV_DIM_TO", dim_to)?,
            on: time("TV_ON", on)?,
            off: time("TV_OFF", off)?,
        })
    }
}

/// "06:00" or "6:00" -> minutes after midnight. "24:00" is allowed as an end.
fn parse_hhmm(s: &str) -> Result<u32, String> {
    let bad = || format!("expected a time like 06:00, got {s:?}");
    let (h, m) = s.trim().split_once(':').ok_or_else(bad)?;
    if m.len() != 2 || !h.chars().chain(m.chars()).all(|c| c.is_ascii_digit()) {
        return Err(bad());
    }
    let (h, m): (u32, u32) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    if m > 59 || h > 24 || (h == 24 && m > 0) {
        return Err(bad());
    }
    Ok(h * 60 + m)
}

/// A block on the day strip. `start_pct` / `len_pct` run along the day;
/// overlapping blocks share the height in lanes (`lane_pct` / `lane_len_pct`).
#[derive(Debug, PartialEq)]
pub struct Block {
    /// Index of the item it came from.
    pub key: usize,
    pub title: String,
    pub time: String,
    pub start_pct: f32,
    pub len_pct: f32,
    pub lane_pct: f32,
    pub lane_len_pct: f32,
}

/// Minimum length used for overlap, so short blocks don't collide visually.
const MIN_MINUTES: u32 = 15;

/// Places timed items (`title`, `time` label, start/end minutes after midnight)
/// on the strip. Items outside the range are dropped, partial ones clipped.
/// Overlapping items share the height in lanes.
pub fn layout(day: DayRange, items: &[(String, String, i64, i64)]) -> Vec<Block> {
    let span = (day.end - day.start) as f32;
    let mut visible: Vec<(usize, &str, &str, u32, u32)> = items
        .iter()
        .enumerate()
        .filter_map(|(key, (title, time, s, e))| {
            let s = (*s).clamp(day.start as i64, day.end as i64) as u32;
            let e = (*e).clamp(day.start as i64, day.end as i64) as u32;
            (s < day.end && e > day.start || s == e && s > day.start && s < day.end).then_some((
                key,
                title.as_str(),
                time.as_str(),
                s,
                e.max(s + MIN_MINUTES),
            ))
        })
        .collect();
    visible.sort_by_key(|v| (v.3, v.4));

    let mut blocks = Vec::with_capacity(visible.len());
    let (mut lanes, mut cluster, mut cluster_end): (Vec<u32>, Vec<(usize, usize)>, u32) =
        (vec![], vec![], 0);
    let finish = |blocks: &mut Vec<Block>, cluster: &mut Vec<(usize, usize)>, lanes: usize| {
        for (i, lane) in cluster.drain(..) {
            blocks[i].lane_len_pct = 100.0 / lanes as f32;
            blocks[i].lane_pct = lane as f32 * 100.0 / lanes as f32;
        }
    };
    for (key, title, time, s, e) in visible {
        if s >= cluster_end {
            finish(&mut blocks, &mut cluster, lanes.len());
            lanes.clear();
        }
        let lane = match lanes.iter().position(|&end| end <= s) {
            Some(free) => {
                lanes[free] = e;
                free
            }
            None => {
                lanes.push(e);
                lanes.len() - 1
            }
        };
        cluster.push((blocks.len(), lane));
        cluster_end = cluster_end.max(e);
        blocks.push(Block {
            key,
            title: title.to_string(),
            time: time.to_string(),
            start_pct: (s - day.start) as f32 * 100.0 / span,
            len_pct: (e.min(day.end) - s) as f32 * 100.0 / span,
            lane_pct: 0.0,
            lane_len_pct: 100.0,
        });
    }
    finish(&mut blocks, &mut cluster, lanes.len());
    blocks
}

/// A row's status on the board.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tag {
    InFlight,
    Landed,
    Delayed,
    Boarding,
    Next,
    OnTime,
    Ready,
}

impl Tag {
    pub fn label(self) -> &'static str {
        match self {
            Tag::InFlight => "IN FLIGHT",
            Tag::Landed => "LANDED",
            Tag::Delayed => "DELAYED",
            Tag::Boarding => "BOARDING",
            Tag::Next => "NEXT",
            Tag::OnTime => "ON TIME",
            Tag::Ready => "READY",
        }
    }

    /// CSS modifier, same names as the phone board's tags.
    pub fn class(self) -> &'static str {
        match self {
            Tag::Landed => "landed",
            Tag::Delayed => "delayed",
            Tag::Boarding | Tag::InFlight => "boarding",
            Tag::Next => "next",
            Tag::OnTime | Tag::Ready => "open",
        }
    }
}

/// A row on the board. `until` (Unix seconds) drives the "n min" countdown
/// next to BOARDING (until it ends) and NEXT (until it starts).
#[derive(Debug, PartialEq)]
pub struct Row {
    pub time: String,
    pub title: String,
    pub meta: String,
    pub tag: Tag,
    pub until: Option<i64>,
}

/// Rows the board has room for, readable from the couch.
pub const MAX_ROWS: usize = 8;

/// Today's events and tasks as board rows, plus how many didn't fit.
///
/// A task I'm doing now is IN FLIGHT wherever it sits.
/// Timed rows first, by start: over → LANDED (a task not done → DELAYED),
/// running → BOARDING, the first one still to come → NEXT, later → ON TIME.
/// Then tasks without a time: IN FLIGHT, DELAYED, READY, LANDED. When there are more
/// than `MAX_ROWS`, landed rows go first, oldest first.
pub fn board(events: &[Event], tasks: &[Task], date: NaiveDate, now: i64) -> (Vec<Row>, usize) {
    let mut timed: Vec<(i64, i64, Row)> = Vec::new();
    for e in events.iter().filter(|e| !e.all_day) {
        let (tag, until) = if now >= e.end {
            (Tag::Landed, None)
        } else if now >= e.start {
            (Tag::Boarding, Some(e.end))
        } else {
            (Tag::OnTime, None)
        };
        let row = Row {
            time: hhmm(e.start),
            title: e.title.clone(),
            meta: String::new(),
            tag,
            until,
        };
        timed.push((e.start, e.end, row));
    }
    let mut untimed = Vec::new();
    for t in tasks {
        let row = |tag, until| Row {
            time: board_time(t, date),
            title: t.title.clone(),
            meta: t.project.clone().unwrap_or_default(),
            tag,
            until,
        };
        match t.scheduled_start {
            Some(start) => {
                let end = start + t.duration_min.unwrap_or(0) * 60;
                let (tag, until) = match board_status(t, date, now) {
                    Status::Landed => (Tag::Landed, None),
                    Status::InFlight => (Tag::InFlight, None),
                    Status::Boarding => (Tag::Boarding, Some(end)),
                    Status::OnTime => (Tag::OnTime, None),
                    _ => (Tag::Delayed, None),
                };
                timed.push((start, end, row(tag, until)));
            }
            None => untimed.push(row(
                match board_status(t, date, now) {
                    Status::Landed => Tag::Landed,
                    Status::InFlight => Tag::InFlight,
                    Status::Delayed => Tag::Delayed,
                    _ => Tag::Ready,
                },
                None,
            )),
        }
    }

    timed.sort_by_key(|(s, e, _)| (*s, *e));
    if let Some(first) = timed
        .iter()
        .filter(|(_, _, r)| r.tag == Tag::OnTime)
        .map(|(s, _, _)| *s)
        .min()
    {
        for (s, _, r) in &mut timed {
            if *s == first && r.tag == Tag::OnTime {
                r.tag = Tag::Next;
                r.until = Some(*s);
            }
        }
    }
    let rank = |t: Tag| match t {
        Tag::InFlight => 0,
        Tag::Delayed => 1,
        Tag::Landed => 3,
        _ => 2,
    };
    untimed.sort_by_key(|r| rank(r.tag));

    let mut rows: Vec<Row> = timed.into_iter().map(|(_, _, r)| r).collect();
    rows.extend(untimed);
    while rows.len() > MAX_ROWS {
        match rows.iter().position(|r| r.tag == Tag::Landed) {
            Some(i) => {
                rows.remove(i);
            }
            None => break,
        }
    }
    let more = rows.len().saturating_sub(MAX_ROWS);
    rows.truncate(MAX_ROWS);
    (rows, more)
}

/// A routine block on the strip's own track (#38): its color, dimmed when a
/// calendar event takes the same time, lit while it runs.
#[derive(Debug, PartialEq)]
pub struct RoutineBlock {
    pub block: Block,
    pub color: String,
    pub dimmed: bool,
    pub now: bool,
}

/// The routine box: the block running now (counting down to its end), or
/// else the next one today (counting down to its start).
#[derive(Debug, PartialEq)]
pub struct RoutineNow {
    pub name: String,
    pub color: String,
    pub project: Option<String>,
    /// "18:00–19:00"
    pub time: String,
    pub running: bool,
    /// Unix seconds: the end while running, else the start.
    pub until: i64,
}

/// Today's blocks on the strip, and the one to show in the routine box.
/// `blocks` are today's active blocks (`routine::for_weekday`).
pub fn routine_today(
    day: DayRange,
    date: NaiveDate,
    now: i64,
    blocks: &[routine::Block],
    events: &[Event],
) -> (Vec<RoutineBlock>, Option<RoutineNow>) {
    let midnight = local_midnight(date).timestamp();
    let spans: Vec<(&routine::Block, i64, i64)> = blocks
        .iter()
        .filter_map(|b| b.times_on(date).map(|(s, e)| (b, s, e)))
        .collect();
    let items: Vec<_> = spans
        .iter()
        .map(|(b, s, e)| {
            (
                b.name.clone(),
                format!("{}–{}", hhmm(*s), hhmm(*e)),
                (s - midnight) / 60,
                (e - midnight) / 60,
            )
        })
        .collect();
    let strip = layout(day, &items)
        .into_iter()
        .map(|block| {
            let (b, s, e) = spans[block.key];
            RoutineBlock {
                color: b.color.clone(),
                dimmed: events
                    .iter()
                    .any(|ev| !ev.all_day && ev.start < e && s < ev.end),
                now: s <= now && now < e,
                block,
            }
        })
        .collect();
    let pick = |(b, s, e): &(&routine::Block, i64, i64), running: bool| RoutineNow {
        name: b.name.clone(),
        color: b.color.clone(),
        project: b.project.clone(),
        time: format!("{}–{}", hhmm(*s), hhmm(*e)),
        running,
        until: if running { *e } else { *s },
    };
    let current = spans
        .iter()
        .filter(|(_, s, e)| *s <= now && now < *e)
        .min_by_key(|(_, _, e)| *e)
        .map(|sp| pick(sp, true))
        .or_else(|| {
            spans
                .iter()
                .filter(|(_, s, _)| *s > now)
                .min_by_key(|(_, s, _)| *s)
                .map(|sp| pick(sp, false))
        });
    (strip, current)
}

/// Segments in a project's progress bar.
pub const SEGMENTS: i64 = 10;

/// A project in the side column: `filled` of `SEGMENTS` lit.
#[derive(Debug, PartialEq)]
pub struct ProjectBar {
    pub name: String,
    pub done: i64,
    pub total: i64,
    pub filled: i64,
}

impl ProjectBar {
    fn from(p: Progress) -> Self {
        Self {
            filled: (p.done * SEGMENTS).checked_div(p.total).unwrap_or(0),
            name: p.name,
            done: p.done,
            total: p.total,
        }
    }

    /// Lit or not, per segment, for the template.
    pub fn segments(&self) -> Vec<bool> {
        (0..SEGMENTS).map(|i| i < self.filled).collect()
    }
}

#[derive(Template)]
#[template(path = "tv.html")]
pub struct TvPage {
    pub day: DayRange,
    pub night: Night,
    pub hours: Vec<HourMark>,
    pub p: Panels,
}

/// Just the data panels, as an HTML fragment the page swaps in every 30 s.
#[derive(Template)]
#[template(path = "tv_panels.html")]
pub struct TvPanels {
    pub p: Panels,
}

/// The parts of the TV that change with the data (see templates/tv_parts.html).
pub struct Panels {
    pub all_day: Vec<String>,
    pub doing: Option<Doing>,
    pub blocks: Vec<Block>,
    pub routine: Vec<RoutineBlock>,
    pub routine_now: Option<RoutineNow>,
    pub rows: Vec<Row>,
    pub more: usize,
    pub projects: Vec<ProjectBar>,
    pub review: Option<Review>,
    pub study: Option<Shown>,
}

/// Unix seconds -> "HH:MM" in the laptop's time zone.
fn hhmm(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map_or_else(String::new, |t| t.format("%H:%M").to_string())
}

/// What the TV shows, as read from the database.
pub struct Today {
    pub events: Vec<Event>,
    pub tasks: Vec<Task>,
    pub projects: Vec<Progress>,
    pub doing: Option<Doing>,
    /// Today's active routine blocks.
    pub routine: Vec<routine::Block>,
    /// Today's end-of-day review, in the evening (#40).
    pub review: Option<Review>,
    /// The due card whose turn it is (#28).
    pub study: Option<Shown>,
}

impl Panels {
    /// Today is `date`; `now` in Unix seconds.
    pub fn new(day: DayRange, date: NaiveDate, now: i64, today: Today) -> Self {
        let Today {
            events,
            tasks,
            projects,
            doing,
            routine,
            review,
            study,
        } = today;
        let (events, tasks) = (events.as_slice(), tasks.as_slice());
        let midnight = local_midnight(date).timestamp();
        // ponytail: minutes = seconds since midnight / 60, off by an hour on DST
        // switch days (Mexico has none); use wall-clock times if that matters.
        let item = |title: &str, s: i64, e: i64| {
            let time = format!("{}–{}", hhmm(s), hhmm(e));
            (
                title.to_string(),
                time,
                (s - midnight) / 60,
                (e - midnight) / 60,
            )
        };
        let mut timed: Vec<_> = events
            .iter()
            .filter(|e| !e.all_day)
            .map(|e| item(&e.title, e.start, e.end))
            .collect();
        timed.extend(tasks.iter().filter_map(|t| {
            let s = t.scheduled_start?;
            Some(item(&t.title, s, s + t.duration_min.unwrap_or(0) * 60))
        }));
        let (rows, more) = board(events, tasks, date, now);
        let (routine, routine_now) = routine_today(day, date, now, &routine, events);
        Self {
            all_day: events
                .iter()
                .filter(|e| e.all_day)
                .map(|e| e.title.clone())
                .collect(),
            doing,
            blocks: layout(day, &timed),
            routine,
            routine_now,
            rows,
            more,
            projects: projects.into_iter().map(ProjectBar::from).collect(),
            review,
            study,
        }
    }
}

impl TvPage {
    pub fn new(day: DayRange, night: Night, p: Panels) -> Self {
        Self {
            day,
            night,
            hours: day.hour_marks(),
            p,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_times() {
        assert_eq!(parse_hhmm("06:00"), Ok(360));
        assert_eq!(parse_hhmm("6:30"), Ok(390));
        assert_eq!(parse_hhmm("24:00"), Ok(1440));
        for bad in ["", "6", "06:0", "25:00", "24:30", "12:60", "+6:00", "ab:cd"] {
            assert!(parse_hhmm(bad).is_err(), "{bad:?} should fail");
        }
    }

    #[test]
    fn night_may_cross_midnight() {
        let n = Night::parse("21:00", "07:00", "06:30", "23:00").unwrap();
        assert_eq!((n.dim_from, n.dim_to, n.on, n.off), (1260, 420, 390, 1380));
        let e = Night::parse("21:00", "07:00", "6.30", "23:00").unwrap_err();
        assert!(e.starts_with("TV_ON: "), "{e}");
    }

    #[test]
    fn end_must_be_after_start() {
        assert!(DayRange::parse("23:00", "06:00").is_err());
        assert!(DayRange::parse("06:00", "06:00").is_err());
    }

    #[test]
    fn hour_marks_span_the_range() {
        let marks = DayRange::parse("06:00", "23:00").unwrap().hour_marks();
        assert_eq!(marks.len(), 18);
        assert_eq!(
            marks[0],
            HourMark {
                label: "06".into(),
                pct: 0.0
            }
        );
        assert_eq!(
            marks[17],
            HourMark {
                label: "23".into(),
                pct: 100.0
            }
        );
    }

    #[test]
    fn hour_marks_skip_partial_hours() {
        let marks = DayRange::parse("06:30", "08:00").unwrap().hour_marks();
        let labels: Vec<_> = marks.iter().map(|m| m.label.as_str()).collect();
        assert_eq!(labels, ["07", "08"]);
        assert!((marks[0].pct - 100.0 / 3.0).abs() < 1e-4);
    }

    fn ev(title: &str, s: i64, e: i64) -> (String, String, i64, i64) {
        (title.into(), String::new(), s, e)
    }

    #[test]
    fn layout_positions_and_clips() {
        let day = DayRange::parse("06:00", "22:00").unwrap(); // 960 minutes
        let blocks = layout(
            day,
            &[
                ev("before", 0, 300),
                ev("morning", 360, 480),
                ev("late", 1290, 1500),
            ],
        );
        assert_eq!(blocks.len(), 2, "item before 06:00 is dropped");
        assert_eq!((blocks[0].start_pct, blocks[0].len_pct), (0.0, 12.5));
        assert_eq!(blocks[1].title, "late");
        assert!(
            (blocks[1].len_pct - 30.0 * 100.0 / 960.0).abs() < 1e-4,
            "clipped at 22:00"
        );
        assert!(blocks.iter().all(|b| b.lane_len_pct == 100.0));
    }

    #[test]
    fn overlapping_blocks_share_lanes() {
        let day = DayRange::parse("00:00", "24:00").unwrap();
        let blocks = layout(
            day,
            &[
                ev("a", 600, 720),
                ev("b", 630, 660),
                ev("c", 690, 750),
                ev("alone", 900, 960),
            ],
        );
        let lanes: Vec<_> = blocks
            .iter()
            .map(|b| (b.title.as_str(), b.lane_pct, b.lane_len_pct))
            .collect();
        // a and b overlap; c fits in b's lane after b ends; "alone" gets the full height.
        assert_eq!(
            lanes,
            [
                ("a", 0.0, 50.0),
                ("b", 50.0, 50.0),
                ("c", 50.0, 50.0),
                ("alone", 0.0, 100.0)
            ]
        );
    }

    const DAY: &str = "2026-03-10";

    fn date() -> NaiveDate {
        DAY.parse().unwrap()
    }

    /// Unix seconds for local `hh:mm` on DAY.
    fn at(hh: i64, mm: i64) -> i64 {
        local_midnight(date()).timestamp() + hh * 3600 + mm * 60
    }

    fn event(title: &str, s: i64, e: i64, all_day: bool) -> Event {
        Event {
            uid: title.into(),
            title: title.into(),
            start: s,
            end: e,
            all_day,
        }
    }

    fn task(title: &str, f: impl FnOnce(&mut Task)) -> Task {
        let mut t = Task {
            id: 1,
            project_id: None,
            project: None,
            title: title.into(),
            notes: String::new(),
            due_date: None,
            scheduled_start: None,
            duration_min: None,
            horizon: "today".into(),
            horizon_date: Some(DAY.into()),
            status: "todo".into(),
            done_at: None,
        };
        f(&mut t);
        t
    }

    fn tags(rows: &[Row]) -> Vec<(&str, &str, Option<i64>)> {
        rows.iter()
            .map(|r| (r.title.as_str(), r.tag.label(), r.until))
            .collect()
    }

    #[test]
    fn board_statuses_at_10_00() {
        let events = [
            event("Standup", at(9, 0), at(9, 15), false),
            event("Review", at(9, 45), at(10, 30), false),
            event("Lunch", at(13, 0), at(14, 0), false),
            event("Holiday", at(0, 0), at(24, 0), true),
        ];
        let tasks = [
            task("Gym", |t| {
                t.scheduled_start = Some(at(7, 0));
                t.duration_min = Some(60);
                t.status = "done".into();
                t.done_at = Some(at(8, 0));
            }),
            task("Call bank", |t| {
                t.scheduled_start = Some(at(8, 30));
                t.duration_min = Some(15);
            }),
            task("Write report", |t| {
                t.scheduled_start = Some(at(11, 0));
                t.duration_min = Some(60);
                t.project = Some("Work".into());
            }),
            task("Dentist", |t| t.scheduled_start = Some(at(16, 0))),
            task("Buy milk", |_| {}),
            task("Carried over", |t| {
                t.horizon_date = Some("2026-03-08".into())
            }),
            task("Rust book", |t| t.status = "doing".into()),
            task("Paid rent", |t| {
                t.status = "done".into();
                t.done_at = Some(at(8, 0));
            }),
        ];
        let (rows, more) = board(&events, &tasks[..5], date(), at(10, 0));
        assert_eq!(more, 0);
        assert_eq!(
            tags(&rows),
            [
                ("Gym", "LANDED", None),
                ("Call bank", "DELAYED", None),
                ("Standup", "LANDED", None),
                ("Review", "BOARDING", Some(at(10, 30))),
                ("Write report", "NEXT", Some(at(11, 0))),
                ("Lunch", "ON TIME", None),
                ("Dentist", "ON TIME", None),
                ("Buy milk", "READY", None),
            ]
        );
        assert_eq!(rows[0].time, "07:00");
        assert_eq!(rows[4].meta, "Work");
        assert_eq!(rows[7].time, "—");

        // Eleven rows: the landed ones make room, oldest first; untimed
        // tasks go in flight, delayed, ready, landed.
        let (rows, more) = board(&events, &tasks, date(), at(10, 0));
        assert_eq!(more, 0);
        assert_eq!(
            tags(&rows),
            [
                ("Call bank", "DELAYED", None),
                ("Review", "BOARDING", Some(at(10, 30))),
                ("Write report", "NEXT", Some(at(11, 0))),
                ("Lunch", "ON TIME", None),
                ("Dentist", "ON TIME", None),
                ("Rust book", "IN FLIGHT", None),
                ("Carried over", "DELAYED", None),
                ("Buy milk", "READY", None),
            ]
        );
    }

    #[test]
    fn board_counts_what_does_not_fit() {
        let tasks: Vec<_> = (0..11).map(|i| task(&format!("t{i}"), |_| {})).collect();
        let (rows, more) = board(&[], &tasks, date(), at(10, 0));
        assert_eq!((rows.len(), more), (MAX_ROWS, 3));
    }

    #[test]
    fn zero_length_event_is_next_then_landed() {
        let events = [event("Pill", at(12, 0), at(12, 0), false)];
        let tag = |now| board(&events, &[], date(), now).0[0].tag;
        assert_eq!(tag(at(11, 59)), Tag::Next);
        assert_eq!(tag(at(12, 0)), Tag::Landed);
    }

    fn rblock(name: &str, start: &str, minutes: i64) -> routine::Block {
        routine::Block {
            id: 0,
            name: name.into(),
            color: "#00aaff".into(),
            weekdays: "tue".into(),
            start_time: start.into(),
            duration_min: minutes,
            project_id: None,
            topic_id: None,
            active: true,
            project: Some("calenDAr".into()),
        }
    }

    #[test]
    fn routine_on_the_strip_and_in_the_box() {
        let day = DayRange::parse("06:00", "23:00").unwrap();
        let blocks = [
            rblock("Reading", "06:30", 60),
            rblock("Gym", "07:30", 90),
            rblock("Projects", "09:00", 180),
            rblock("Rust", "18:00", 60),
        ];
        let events = [
            event("Standup", at(9, 0), at(9, 15), false),
            event("Holiday", at(0, 0), at(24, 0), true),
        ];
        let at_8 = at(8, 0);
        let (strip, now) = routine_today(day, date(), at_8, &blocks, &events);
        let flags: Vec<_> = strip
            .iter()
            .map(|r| (r.block.title.as_str(), r.dimmed, r.now))
            .collect();
        assert_eq!(
            flags,
            [
                ("Reading", false, false),
                ("Gym", false, true),
                ("Projects", true, false), // Standup takes 09:00-09:15
                ("Rust", false, false),
            ],
            "all-day events don't dim"
        );
        assert_eq!(strip[1].block.time, "07:30–09:00");
        assert_eq!(
            now,
            Some(RoutineNow {
                name: "Gym".into(),
                color: "#00aaff".into(),
                project: Some("calenDAr".into()),
                time: "07:30–09:00".into(),
                running: true,
                until: at(9, 0),
            })
        );

        // Between blocks: the next one, counting down to its start.
        let now = routine_today(day, date(), at(12, 30), &blocks, &events).1;
        let now = now.unwrap();
        assert_eq!(
            (now.name.as_str(), now.running, now.until),
            ("Rust", false, at(18, 0))
        );
        // Ends exactly at 19:00: nothing left after that.
        assert!(
            routine_today(day, date(), at(19, 0), &blocks, &events)
                .1
                .is_none()
        );
    }

    #[test]
    fn project_segments() {
        let bar = |done, total| {
            ProjectBar::from(Progress {
                name: "p".into(),
                done,
                total,
            })
            .filled
        };
        assert_eq!(bar(0, 4), 0);
        assert_eq!(bar(3, 7), 4);
        assert_eq!(bar(6, 7), 8, "rounds down: full only when all done");
        assert_eq!(bar(7, 7), 10);
        assert_eq!(bar(0, 0), 0);
    }
}
