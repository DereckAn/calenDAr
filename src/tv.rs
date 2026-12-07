//! The TV screen: page template and the timeline's hour range.

use askama::Template;
use chrono::{Local, TimeZone};

use crate::calendar::{Event, today_bounds};

/// The part of the day the timeline shows, in minutes after midnight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DayRange {
    pub start: u32,
    pub end: u32,
}

/// A full-hour line on the timeline, `top_pct` from the top (0–100).
#[derive(Debug, PartialEq)]
pub struct HourMark {
    pub label: String,
    pub top_pct: f32,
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

    /// One mark per full hour inside the range.
    pub fn hour_marks(&self) -> Vec<HourMark> {
        let span = (self.end - self.start) as f32;
        (self.start.div_ceil(60)..=self.end / 60)
            .map(|h| HourMark {
                label: format!("{h:02}:00"),
                top_pct: (h * 60 - self.start) as f32 * 100.0 / span,
            })
            .collect()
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

/// An event drawn on the timeline. Positions are percentages of the timeline area.
#[derive(Debug, PartialEq)]
pub struct EventBox {
    pub title: String,
    pub time: String,
    pub top_pct: f32,
    pub height_pct: f32,
    pub left_pct: f32,
    pub width_pct: f32,
}

/// Minimum height used for overlap, so short events don't collide visually.
const MIN_MINUTES: u32 = 15;

/// Places timed events (`title`, `time` label, start/end minutes after midnight)
/// on the timeline. Events outside the range are dropped, partial ones clipped.
/// Overlapping events share the width in lanes.
pub fn layout(day: DayRange, events: &[(String, String, i64, i64)]) -> Vec<EventBox> {
    let span = (day.end - day.start) as f32;
    let mut visible: Vec<(&str, &str, u32, u32)> =
        events
            .iter()
            .filter_map(|(title, time, s, e)| {
                let s = (*s).clamp(day.start as i64, day.end as i64) as u32;
                let e = (*e).clamp(day.start as i64, day.end as i64) as u32;
                (s < day.end && e > day.start || s == e && s > day.start && s < day.end)
                    .then_some((title.as_str(), time.as_str(), s, e.max(s + MIN_MINUTES)))
            })
            .collect();
    visible.sort_by_key(|v| (v.2, v.3));

    let mut boxes = Vec::with_capacity(visible.len());
    let (mut lanes, mut cluster, mut cluster_end): (Vec<u32>, Vec<(usize, usize)>, u32) =
        (vec![], vec![], 0);
    let finish = |boxes: &mut Vec<EventBox>, cluster: &mut Vec<(usize, usize)>, lanes: usize| {
        for (i, lane) in cluster.drain(..) {
            boxes[i].width_pct = 100.0 / lanes as f32;
            boxes[i].left_pct = lane as f32 * 100.0 / lanes as f32;
        }
    };
    for (title, time, s, e) in visible {
        if s >= cluster_end {
            finish(&mut boxes, &mut cluster, lanes.len());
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
        cluster.push((boxes.len(), lane));
        cluster_end = cluster_end.max(e);
        boxes.push(EventBox {
            title: title.to_string(),
            time: time.to_string(),
            top_pct: (s - day.start) as f32 * 100.0 / span,
            height_pct: (e.min(day.end) - s) as f32 * 100.0 / span,
            left_pct: 0.0,
            width_pct: 100.0,
        });
    }
    finish(&mut boxes, &mut cluster, lanes.len());
    boxes
}

#[derive(Template)]
#[template(path = "tv.html")]
pub struct TvPage {
    pub day: DayRange,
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
    pub events: Vec<EventBox>,
    pub now: Option<Slot>,
    pub next: Option<Slot>,
}

/// An item in the Now / Next panel. `start` / `end` are Unix seconds, for the
/// page's countdown script.
#[derive(Debug, PartialEq)]
pub struct Slot {
    pub title: String,
    pub start: i64,
    pub end: i64,
    pub start_hhmm: String,
    pub end_hhmm: String,
}

impl Slot {
    fn from(e: &Event) -> Self {
        Self {
            title: e.title.clone(),
            start: e.start,
            end: e.end,
            start_hhmm: hhmm(e.start),
            end_hhmm: hhmm(e.end),
        }
    }
}

/// What's on at `now` and what comes next, among timed events.
/// Now: of the running events, the one that ends soonest (the page reloads
/// when it ends and the next running one takes over). Next: the earliest one
/// starting after `now`. An event is running from `start` up to, not including, `end`.
pub fn now_next(events: &[Event], now: i64) -> (Option<&Event>, Option<&Event>) {
    let timed = || events.iter().filter(|e| !e.all_day);
    let current = timed()
        .filter(|e| e.start <= now && now < e.end)
        .min_by_key(|e| (e.end, e.start));
    let next = timed()
        .filter(|e| e.start > now)
        .min_by_key(|e| (e.start, e.end));
    (current, next)
}

/// Unix seconds -> "HH:MM" in the laptop's time zone.
fn hhmm(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map_or_else(String::new, |t| t.format("%H:%M").to_string())
}

impl Panels {
    /// `now` in Unix seconds.
    pub fn new(day: DayRange, events: &[Event], now: i64) -> Self {
        let (midnight, _) = today_bounds();
        let (current, next) = now_next(events, now);
        // ponytail: minutes = seconds since midnight / 60, off by an hour on DST
        // switch days (Mexico has none); use wall-clock times if that matters.
        let timed: Vec<_> = events
            .iter()
            .filter(|e| !e.all_day)
            .map(|e| {
                let time = format!("{}–{}", hhmm(e.start), hhmm(e.end));
                (
                    e.title.clone(),
                    time,
                    (e.start - midnight) / 60,
                    (e.end - midnight) / 60,
                )
            })
            .collect();
        Self {
            all_day: events
                .iter()
                .filter(|e| e.all_day)
                .map(|e| e.title.clone())
                .collect(),
            events: layout(day, &timed),
            now: current.map(Slot::from),
            next: next.map(Slot::from),
        }
    }
}

impl TvPage {
    pub fn new(day: DayRange, events: &[Event], now: i64) -> Self {
        Self {
            day,
            hours: day.hour_marks(),
            p: Panels::new(day, events, now),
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
                label: "06:00".into(),
                top_pct: 0.0
            }
        );
        assert_eq!(
            marks[17],
            HourMark {
                label: "23:00".into(),
                top_pct: 100.0
            }
        );
    }

    #[test]
    fn hour_marks_skip_partial_hours() {
        let marks = DayRange::parse("06:30", "08:00").unwrap().hour_marks();
        let labels: Vec<_> = marks.iter().map(|m| m.label.as_str()).collect();
        assert_eq!(labels, ["07:00", "08:00"]);
        assert!((marks[0].top_pct - 100.0 / 3.0).abs() < 1e-4);
    }

    fn ev(title: &str, s: i64, e: i64) -> (String, String, i64, i64) {
        (title.into(), String::new(), s, e)
    }

    #[test]
    fn layout_positions_and_clips() {
        let day = DayRange::parse("06:00", "22:00").unwrap(); // 960 minutes
        let boxes = layout(
            day,
            &[
                ev("before", 0, 300),
                ev("morning", 360, 480),
                ev("late", 1290, 1500),
            ],
        );
        assert_eq!(boxes.len(), 2, "event before 06:00 is dropped");
        assert_eq!((boxes[0].top_pct, boxes[0].height_pct), (0.0, 12.5));
        assert_eq!(boxes[1].title, "late");
        assert!(
            (boxes[1].height_pct - 30.0 * 100.0 / 960.0).abs() < 1e-4,
            "clipped at 22:00"
        );
        assert!(boxes.iter().all(|b| b.width_pct == 100.0));
    }

    #[test]
    fn overlapping_events_share_lanes() {
        let day = DayRange::parse("00:00", "24:00").unwrap();
        let boxes = layout(
            day,
            &[
                ev("a", 600, 720),
                ev("b", 630, 660),
                ev("c", 690, 750),
                ev("alone", 900, 960),
            ],
        );
        let lanes: Vec<_> = boxes
            .iter()
            .map(|b| (b.title.as_str(), b.left_pct, b.width_pct))
            .collect();
        // a and b overlap; c fits in b's lane after b ends; "alone" gets the full width.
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

    #[test]
    fn now_next_at_event_boundaries() {
        // Fake clock: minutes after an arbitrary midnight.
        let t = |min: i64| 1_000_000 + min * 60;
        let e = |title: &str, s: i64, en: i64, all_day: bool| Event {
            uid: title.into(),
            title: title.into(),
            start: t(s),
            end: t(en),
            all_day,
        };
        let events = [
            e("A", 600, 660, false), // 10:00-11:00
            e("B", 630, 645, false), // 10:30-10:45, inside A
            e("D", 720, 720, false), // 12:00, zero length
            e("C", 780, 840, false), // 13:00-14:00
            e("Holiday", 0, 1440, true),
        ];
        let at = |min| {
            let (now, next) = now_next(&events, t(min));
            (
                now.map(|e| e.title.as_str()),
                next.map(|e| e.title.as_str()),
            )
        };
        assert_eq!(
            at(540),
            (None, Some("A")),
            "09:00 free; all-day is never 'now'"
        );
        assert_eq!(at(600), (Some("A"), Some("B")), "10:00 A starts");
        assert_eq!(
            at(630),
            (Some("B"), Some("D")),
            "10:30 B ends sooner, so it's 'now'"
        );
        assert_eq!(
            at(645),
            (Some("A"), Some("D")),
            "10:45 B is over, back to A"
        );
        assert_eq!(at(660), (None, Some("D")), "11:00 A is over");
        assert_eq!(
            at(720),
            (None, Some("C")),
            "12:00 zero-length D is never 'now'"
        );
        assert_eq!(at(839), (Some("C"), None), "13:59 last event, nothing next");
        assert_eq!(at(840), (None, None), "14:00 done for the day");
    }
}
