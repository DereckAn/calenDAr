//! Spaced repetition (#27): which cards to ask now, and when a rated card
//! comes back. The dates come from FSRS (`rs_fsrs`) with its default
//! settings: a card returns when I'd remember it about 90% of the time.

use std::sync::Mutex;

use chrono::{DateTime, Utc};
use rs_fsrs::{FSRS, Rating, State};
use sqlx::SqlitePool;

use crate::mastery::{self, Level};
use crate::study::Card;

/// The cards to ask at `now`: the ones due for review, longest overdue first,
/// then new cards, oldest first. New cards stop at `new_per_day`, counting the
/// ones first rated since `midnight`. Paused topics are left out.
pub async fn queue(
    pool: &SqlitePool,
    now: i64,
    midnight: i64,
    new_per_day: u32,
) -> sqlx::Result<Vec<Card>> {
    const SELECT: &str = "SELECT c.id, c.topic_id, c.question, c.answer, c.source
        FROM cards c JOIN topics t ON t.id = c.topic_id AND t.active = 1";
    let mut cards: Vec<Card> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE c.state != 0 AND c.due <= ? ORDER BY c.due, c.id"
    )))
    .bind(now)
    .fetch_all(pool)
    .await?;
    let started: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT card_id FROM review_log
         GROUP BY card_id HAVING min(reviewed_at) >= ?)",
    )
    .bind(midnight)
    .fetch_one(pool)
    .await?;
    let new: Vec<Card> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE c.state = 0 ORDER BY c.id LIMIT ?"
    )))
    // A negative LIMIT means no limit in SQLite.
    .bind((i64::from(new_per_day) - started).max(0))
    .fetch_all(pool)
    .await?;
    cards.extend(new);
    Ok(cards)
}

/// The card on the TV (#28), shared by everyone who asks. Kept in memory:
/// after a restart it starts over at the top of the queue.
pub struct Rotation {
    pub new_per_day: u32,
    /// How long a card stays on, and when its answer shows, in seconds.
    rotate: i64,
    reveal: i64,
    /// The card's id and since when it's on.
    showing: Mutex<Option<(i64, i64)>>,
}

/// A card as the TV shows it.
#[derive(Debug, PartialEq)]
pub struct Shown {
    pub card: Card,
    pub topic: String,
    /// How well I know the topic (#74).
    pub level: Level,
    /// When the answer shows, Unix seconds.
    pub reveal_at: i64,
    pub revealed: bool,
}

impl Rotation {
    /// From `STUDY_NEW_PER_DAY`, `STUDY_ROTATE_MIN` and `STUDY_REVEAL_SEC`.
    pub fn parse(new_per_day: &str, rotate_min: &str, reveal_sec: &str) -> Result<Self, String> {
        let num = |name: &str, v: &str| {
            v.trim()
                .parse::<u32>()
                .map_err(|_| format!("{name}: expected a whole number, got {v:?}"))
        };
        let rotate = i64::from(num("STUDY_ROTATE_MIN", rotate_min)?) * 60;
        let reveal = i64::from(num("STUDY_REVEAL_SEC", reveal_sec)?);
        if reveal >= rotate {
            return Err("STUDY_REVEAL_SEC must be shorter than STUDY_ROTATE_MIN".into());
        }
        Ok(Self {
            new_per_day: num("STUDY_NEW_PER_DAY", new_per_day)?,
            rotate,
            reveal,
            showing: Mutex::new(None),
        })
    }

    /// The card to show at `now`, None when nothing is due. It stays on until
    /// its time is up or it's no longer due (rated, deleted, paused); then
    /// comes the one after it in the queue, and after the last the first.
    pub async fn current(
        &self,
        pool: &SqlitePool,
        now: i64,
        midnight: i64,
    ) -> sqlx::Result<Option<Shown>> {
        let queue = queue(pool, now, midnight, self.new_per_day).await?;
        let Some((card, since)) = self.pick(queue, now) else {
            return Ok(None);
        };
        let topic = mastery::standings(pool, now)
            .await?
            .into_iter()
            .find(|t| t.topic_id == card.topic_id);
        let reveal_at = since + self.reveal;
        Ok(Some(Shown {
            card,
            level: topic.as_ref().map_or(Level::Learning, |t| t.level()),
            topic: topic.map(|t| t.name).unwrap_or_default(),
            reveal_at,
            revealed: now >= reveal_at,
        }))
    }

    fn pick(&self, mut queue: Vec<Card>, now: i64) -> Option<(Card, i64)> {
        let mut showing = self.showing.lock().unwrap();
        let on = showing.and_then(|(id, since)| {
            let at = queue.iter().position(|c| c.id == id)?;
            Some((at, since))
        });
        let (at, since) = match on {
            Some((at, since)) if now < since + self.rotate => (at, since),
            Some((at, _)) => ((at + 1) % queue.len(), now),
            None => (0, now),
        };
        *showing = queue.get(at).map(|c| (c.id, since));
        (at < queue.len()).then(|| (queue.swap_remove(at), since))
    }
}

#[derive(sqlx::FromRow)]
struct Schedule {
    due: i64,
    state: i64,
    stability: f64,
    difficulty: f64,
    scheduled_days: i64,
    reps: i32,
    lapses: i32,
    last_review: Option<i64>,
}

fn utc(t: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(t, 0).unwrap_or_default()
}

/// Records how well I remembered a card and sets when it comes back. Returns
/// the new due time, None when there is no such card or it isn't due: a double
/// tap must not count twice.
pub async fn rate(
    pool: &SqlitePool,
    card_id: i64,
    rating: Rating,
    now: i64,
) -> sqlx::Result<Option<i64>> {
    // Takes the write lock before reading, so two taps can't both see it due.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let Some(s): Option<Schedule> = sqlx::query_as(
        "SELECT due, state, stability, difficulty, scheduled_days, reps, lapses, last_review
         FROM cards WHERE id = ? AND due <= ?",
    )
    .bind(card_id)
    .bind(now)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let card = rs_fsrs::Card {
        due: utc(s.due),
        stability: s.stability,
        difficulty: s.difficulty,
        elapsed_days: 0, // set by the scheduler from last_review
        scheduled_days: s.scheduled_days,
        reps: s.reps,
        lapses: s.lapses,
        state: match s.state {
            1 => State::Learning,
            2 => State::Review,
            3 => State::Relearning,
            _ => State::New,
        },
        last_review: utc(s.last_review.unwrap_or(now)),
    };
    let next = FSRS::default().next(card, utc(now), rating).card;
    let due = next.due.timestamp();
    sqlx::query(
        "UPDATE cards SET due = ?, state = ?, stability = ?, difficulty = ?,
            scheduled_days = ?, reps = ?, lapses = ?, last_review = ?
         WHERE id = ?",
    )
    .bind(due)
    .bind(next.state as i64)
    .bind(next.stability)
    .bind(next.difficulty)
    .bind(next.scheduled_days)
    .bind(next.reps)
    .bind(next.lapses)
    .bind(now)
    .bind(card_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO review_log (card_id, rating, reviewed_at) VALUES (?, ?, ?)")
        .bind(card_id)
        .bind(rating as i64)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(due))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::study::{self, CardEdit, TopicEdit};

    const DAY: i64 = 86_400;
    const T0: i64 = 1_800_000_000;

    /// A topic with `n` new cards, ids 1 to `n`.
    async fn with_cards(n: usize) -> SqlitePool {
        let pool = crate::connect("sqlite::memory:").await.unwrap();
        let topic = study::create_topic(&pool, "Rust", T0).await.unwrap();
        let e = CardEdit {
            question: "Q".into(),
            answer: "A".into(),
            source: String::new(),
        };
        let cards = vec![e; n];
        assert!(
            study::create_cards(&pool, topic, &cards, None, T0)
                .await
                .unwrap()
        );
        pool
    }

    async fn ids(pool: &SqlitePool, now: i64, midnight: i64, new: u32) -> Vec<i64> {
        let q = queue(pool, now, midnight, new).await.unwrap();
        q.iter().map(|c| c.id).collect()
    }

    #[tokio::test]
    async fn good_pushes_the_card_out_and_again_brings_it_back() {
        let pool = with_cards(1).await;
        let mut now = T0;
        let mut gaps = Vec::new();
        for _ in 0..5 {
            let due = rate(&pool, 1, Rating::Good, now).await.unwrap().unwrap();
            gaps.push(due - now);
            now = due;
        }
        assert!(gaps[0] < DAY, "a first Good is asked again the same day");
        assert!(gaps.is_sorted_by(|a, b| a < b), "{gaps:?}");
        assert!(gaps[4] > 21 * DAY, "{gaps:?}");

        // Forgotten: back within the day, and the next Good is a short step.
        let due = rate(&pool, 1, Rating::Again, now).await.unwrap().unwrap();
        assert!(due > now && due - now < DAY);
        let again = rate(&pool, 1, Rating::Good, due).await.unwrap().unwrap();
        assert!(again - due < gaps[4]);

        let (state, reps, lapses, last, logged): (i64, i64, i64, i64, String) = sqlx::query_as(
            "SELECT state, reps, lapses, last_review,
                (SELECT group_concat(rating, '') FROM review_log) FROM cards",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((state, reps, lapses, last), (2, 7, 1, due));
        assert_eq!(logged, "3333313");

        // No such card; or a second tap, when it isn't due anymore.
        assert_eq!(rate(&pool, 9, Rating::Good, now).await.unwrap(), None);
        assert_eq!(rate(&pool, 1, Rating::Good, due).await.unwrap(), None);
    }

    #[tokio::test]
    async fn cards_take_turns_on_the_tv() {
        let pool = with_cards(3).await;
        let r = Rotation::parse("10", "10", "20").unwrap();
        let at = async |t: i64| {
            let shown = r.current(&pool, T0 + t, T0).await.unwrap();
            shown.map(|s| (s.card.id, s.revealed))
        };
        // The question, then its answer, until the 10 minutes are over.
        assert_eq!(at(0).await, Some((1, false)));
        assert_eq!(at(19).await, Some((1, false)));
        assert_eq!(at(20).await, Some((1, true)));
        assert_eq!(at(599).await, Some((1, true)));
        assert_eq!(at(605).await, Some((2, false)));
        // Its 20 seconds count from when it came on.
        assert_eq!(at(620).await, Some((2, false)));
        assert_eq!(at(625).await, Some((2, true)));

        // Rated: it makes room at once. After the last card, the first.
        rate(&pool, 2, Rating::Easy, T0 + 630).await.unwrap();
        assert_eq!(at(631).await, Some((1, false)));
        assert_eq!(at(1231).await, Some((3, false)));
        assert_eq!(at(1831).await, Some((1, false)));

        // One card left: it asks again. None left: nothing to show.
        rate(&pool, 3, Rating::Easy, T0 + 1840).await.unwrap();
        assert_eq!(at(1900).await, Some((1, true)));
        assert_eq!(at(2431).await, Some((1, false)));
        rate(&pool, 1, Rating::Easy, T0 + 2440).await.unwrap();
        assert_eq!(at(2441).await, None);
    }

    #[test]
    fn rotation_settings() {
        assert!(Rotation::parse("0", "1", "0").is_ok());
        for (new, rotate, reveal) in [
            ("ten", "10", "20"),
            ("-1", "10", "20"),
            ("10", "0", "0"),
            ("10", "1", "60"),
        ] {
            assert!(Rotation::parse(new, rotate, reveal).is_err());
        }
    }

    #[tokio::test]
    async fn better_ratings_wait_longer() {
        let pool = with_cards(4).await;
        let mut dues = Vec::new();
        for (id, r) in (1..).zip([Rating::Again, Rating::Hard, Rating::Good, Rating::Easy]) {
            dues.push(rate(&pool, id, r, T0).await.unwrap().unwrap());
        }
        assert!(dues.is_sorted_by(|a, b| a < b), "{dues:?}");
    }

    #[tokio::test]
    async fn queue_is_overdue_first_then_new_up_to_the_limit() {
        let pool = with_cards(6).await;
        assert_eq!(ids(&pool, T0, T0, 3).await, [1, 2, 3]);
        assert!(ids(&pool, T0, T0, 0).await.is_empty());

        // Two started today: one new card left today. Not due yet, they wait.
        rate(&pool, 2, Rating::Good, T0).await.unwrap(); // 10 min
        rate(&pool, 1, Rating::Again, T0 + 60).await.unwrap(); // 1 min
        assert_eq!(ids(&pool, T0 + 60, T0, 3).await, [3]);
        // Once due they come first, longest overdue at the top. Rating them
        // again doesn't use up another new card.
        assert_eq!(ids(&pool, T0 + 900, T0, 3).await, [1, 2, 3]);
        rate(&pool, 1, Rating::Again, T0 + 900).await.unwrap();
        assert_eq!(ids(&pool, T0 + 900, T0, 3).await, [2, 3]);
        // A lowered limit asks no new cards rather than all of them.
        assert_eq!(ids(&pool, T0 + 900, T0, 1).await, [2]);

        // The next day the limit starts over.
        let tomorrow = T0 + DAY;
        assert_eq!(ids(&pool, tomorrow, tomorrow, 3).await, [2, 1, 3, 4, 5]);

        // A paused topic asks nothing.
        let paused = TopicEdit {
            name: "Rust".into(),
            color: "#4c8dff".into(),
            active: false,
        };
        study::update_topic(&pool, 1, &paused).await.unwrap();
        assert!(ids(&pool, tomorrow, tomorrow, 3).await.is_empty());
    }
}
