//! How well I know each topic (#74), from my ratings and the cards' FSRS
//! intervals: learning, weak or mastered. FSRS decides when a card comes back;
//! this only says which topics need re-reading.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

// The thresholds, all in one place.
/// The success rate counts the ratings of this many days.
const RATE_DAYS: i64 = 14;
/// Below this success rate (%) a topic is weak...
const WEAK_RATE: i64 = 80;
/// ...if at least this many of its cards were missed: one alone is FSRS's job.
const WEAK_RATE_MISSED: i64 = 2;
/// This many cards missed within a week make it weak at any rate.
const WEAK_MISSED: i64 = 3;
const WEEK_DAYS: i64 = 7;
/// Mastered: every card's interval is at least this many days...
const MASTERED_DAYS: i64 = 21;
/// ...and the success rate (%), if there were ratings, at least this.
const MASTERED_RATE: i64 = 90;
/// Most missed cards named as what to re-read.
const MAX_REREAD: usize = 5;

const DAY: i64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Learning,
    Weak,
    Mastered,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Learning => "Learning",
            Level::Weak => "Weak",
            Level::Mastered => "Mastered",
        }
    }

    /// CSS modifier, the same as the board's tags.
    pub fn class(self) -> &'static str {
        match self {
            Level::Learning => "open",
            Level::Weak => "delayed",
            Level::Mastered => "landed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Standing {
    pub topic_id: i64,
    pub name: String,
    pub active: bool,
    cards: i64,
    /// Cards not yet at a mastered interval.
    short: i64,
    /// Ratings in `RATE_DAYS`, and the ones that weren't Again.
    ratings: i64,
    good: i64,
    /// Different cards missed in `RATE_DAYS` and in `WEEK_DAYS`.
    missed: i64,
    pub missed_week: i64,
}

impl Standing {
    pub fn level(&self) -> Level {
        let below = |rate: i64| self.good * 100 < rate * self.ratings;
        if self.missed_week >= WEAK_MISSED || (self.missed >= WEAK_RATE_MISSED && below(WEAK_RATE))
        {
            Level::Weak
        } else if self.cards > 0 && self.short == 0 && !below(MASTERED_RATE) {
            Level::Mastered
        } else {
            Level::Learning
        }
    }

    /// Success rate in percent, None without ratings.
    pub fn rate(&self) -> Option<i64> {
        (self.good * 100).checked_div(self.ratings)
    }
}

/// Every topic's standing at `at` (Unix seconds).
pub async fn standings(pool: &SqlitePool, at: i64) -> sqlx::Result<Vec<Standing>> {
    sqlx::query_as(
        "SELECT t.id AS topic_id, t.name, t.active,
                count(DISTINCT c.id) AS cards,
                count(DISTINCT CASE WHEN c.state != 2 OR c.scheduled_days < ?1 THEN c.id END) AS short,
                count(l.id) AS ratings,
                count(CASE WHEN l.rating > 1 THEN 1 END) AS good,
                count(DISTINCT CASE WHEN l.rating = 1 THEN c.id END) AS missed,
                count(DISTINCT CASE WHEN l.rating = 1 AND l.reviewed_at > ?2 THEN c.id END)
                    AS missed_week
         FROM topics t
         LEFT JOIN cards c ON c.topic_id = t.id
         LEFT JOIN review_log l
                ON l.card_id = c.id AND l.reviewed_at > ?3 AND l.reviewed_at <= ?4
         GROUP BY t.id ORDER BY t.name COLLATE NOCASE, t.id",
    )
    .bind(MASTERED_DAYS)
    .bind(at - WEEK_DAYS * DAY)
    .bind(at - RATE_DAYS * DAY)
    .bind(at)
    .fetch_all(pool)
    .await
}

/// A topic to re-study, and the cards that say what to re-read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeakTopic {
    pub topic_id: i64,
    pub topic: String,
    pub success_rate: i64,
    /// Latest first.
    pub missed_cards: Vec<Reread>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct Reread {
    pub question: String,
    /// Book, page or link, when the card has one.
    pub source: String,
}

/// The weak topics at `at`, paused ones left out.
pub async fn weak(pool: &SqlitePool, at: i64) -> sqlx::Result<Vec<WeakTopic>> {
    let mut found = Vec::new();
    for s in standings(pool, at).await? {
        if !s.active || s.level() != Level::Weak {
            continue;
        }
        let missed_cards = sqlx::query_as(
            "SELECT c.question, c.source FROM cards c JOIN review_log l ON l.card_id = c.id
             WHERE c.topic_id = ? AND l.rating = 1 AND l.reviewed_at > ? AND l.reviewed_at <= ?
             GROUP BY c.id ORDER BY max(l.reviewed_at) DESC, c.id LIMIT ?",
        )
        .bind(s.topic_id)
        .bind(at - RATE_DAYS * DAY)
        .bind(at)
        .bind(MAX_REREAD as i64)
        .fetch_all(pool)
        .await?;
        found.push(WeakTopic {
            topic_id: s.topic_id,
            success_rate: s.rate().unwrap_or(0),
            topic: s.name,
            missed_cards,
        });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::study::{self, CardEdit};

    const T0: i64 = 1_800_000_000;

    async fn log(pool: &SqlitePool, card: i64, rating: i64, at: i64) {
        sqlx::query("INSERT INTO review_log (card_id, rating, reviewed_at) VALUES (?, ?, ?)")
            .bind(card)
            .bind(rating)
            .bind(at)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn learning_weak_mastered() {
        let pool = crate::connect("sqlite::memory:").await.unwrap();
        let topic = study::create_topic(&pool, "Rust", 0).await.unwrap();
        study::create_topic(&pool, "Empty", 0).await.unwrap();
        let cards: Vec<CardEdit> = (1..=4)
            .map(|i| CardEdit {
                question: format!("Q{i}"),
                answer: "A".into(),
                source: "Book".into(),
            })
            .collect();
        study::create_cards(&pool, topic, &cards, None, 0)
            .await
            .unwrap();
        let level = async |at: i64| {
            let all = standings(&pool, at).await.unwrap();
            assert_eq!(all[0].level(), Level::Learning, "a topic with no cards");
            all[1].level()
        };
        assert_eq!(level(T0).await, Level::Learning);

        // One card, however often it's missed, doesn't make the topic weak.
        log(&pool, 1, 1, T0).await;
        log(&pool, 1, 1, T0 + 60).await;
        assert_eq!(level(T0 + 60).await, Level::Learning);
        // A second one does while the rate is low (1 of 4 right).
        log(&pool, 2, 1, T0 + 120).await;
        log(&pool, 3, 3, T0 + 120).await;
        assert_eq!(level(T0 + 120).await, Level::Weak);
        let weak_now = weak(&pool, T0 + 120).await.unwrap();
        assert_eq!(weak_now[0].success_rate, 25);
        let reread: Vec<_> = weak_now[0]
            .missed_cards
            .iter()
            .map(|c| &c.question)
            .collect();
        assert_eq!(reread, ["Q2", "Q1"]);

        // Enough right answers: recovered. 12 of 15 is exactly 80%.
        for i in 0..11 {
            log(&pool, 3, 3, T0 + 200 + i).await;
        }
        assert_eq!(level(T0 + 300).await, Level::Learning);
        // Three cards missed in a week are weak at any rate...
        log(&pool, 4, 1, T0 + 400).await;
        for i in 0..50 {
            log(&pool, 3, 4, T0 + 500 + i).await;
        }
        assert_eq!(level(T0 + 600).await, Level::Weak);
        // ...until the week is over.
        assert_eq!(level(T0 + 600 + 7 * DAY).await, Level::Learning);

        // Mastered: every card at 21+ days, and nothing going wrong lately.
        let long = |days: i64| {
            sqlx::query("UPDATE cards SET state = 2, last_review = 1, scheduled_days = ?")
                .bind(days)
                .execute(&pool)
        };
        long(20).await.unwrap();
        assert_eq!(level(T0 + 30 * DAY).await, Level::Learning);
        long(21).await.unwrap();
        assert_eq!(level(T0 + 30 * DAY).await, Level::Mastered);
        assert_eq!(level(T0 + 600).await, Level::Weak);

        // A paused topic isn't suggested.
        sqlx::query("UPDATE topics SET active = 0")
            .execute(&pool)
            .await
            .unwrap();
        assert!(weak(&pool, T0 + 600).await.unwrap().is_empty());
    }
}
