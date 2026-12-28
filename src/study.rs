//! Study topics and their question/answer cards (#26). Which cards
//! to ask and when they come back is in srs.rs.

use sqlx::SqlitePool;

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Topic {
    pub id: i64,
    pub name: String,
    pub color: String,
    pub active: bool,
    /// How many cards it has.
    pub cards: i64,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Card {
    pub id: i64,
    pub topic_id: i64,
    pub question: String,
    pub answer: String,
    pub source: String,
}

/// What the topic form sets.
#[derive(Debug, Clone, PartialEq)]
pub struct TopicEdit {
    pub name: String,
    pub color: String,
    pub active: bool,
}

/// What the card form sets.
#[derive(Debug, Clone, PartialEq)]
pub struct CardEdit {
    pub question: String,
    pub answer: String,
    pub source: String,
}

/// Every topic, active ones first, by name.
pub async fn topics(pool: &SqlitePool) -> sqlx::Result<Vec<Topic>> {
    sqlx::query_as(
        "SELECT id, name, color, active,
                (SELECT count(*) FROM cards WHERE topic_id = topics.id) AS cards
         FROM topics ORDER BY active DESC, name COLLATE NOCASE, id",
    )
    .fetch_all(pool)
    .await
}

pub async fn topic(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<Topic>> {
    Ok(topics(pool).await?.into_iter().find(|t| t.id == id))
}

pub async fn create_topic(pool: &SqlitePool, name: &str, now: i64) -> sqlx::Result<i64> {
    sqlx::query_scalar("INSERT INTO topics (name, created_at) VALUES (?, ?) RETURNING id")
        .bind(name)
        .bind(now)
        .fetch_one(pool)
        .await
}

/// False when there is no such topic.
pub async fn update_topic(pool: &SqlitePool, id: i64, e: &TopicEdit) -> sqlx::Result<bool> {
    let r = sqlx::query("UPDATE topics SET name = ?, color = ?, active = ? WHERE id = ?")
        .bind(&e.name)
        .bind(&e.color)
        .bind(e.active)
        .bind(id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Deletes the topic with its cards and their reviews.
pub async fn delete_topic(pool: &SqlitePool, id: i64) -> sqlx::Result<bool> {
    let r = sqlx::query("DELETE FROM topics WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// A topic's cards, newest first.
pub async fn cards(pool: &SqlitePool, topic_id: i64) -> sqlx::Result<Vec<Card>> {
    sqlx::query_as(
        "SELECT id, topic_id, question, answer, source FROM cards
         WHERE topic_id = ? ORDER BY id DESC",
    )
    .bind(topic_id)
    .fetch_all(pool)
    .await
}

pub async fn card(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<Card>> {
    sqlx::query_as("SELECT id, topic_id, question, answer, source FROM cards WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Adds new cards, due now: all of them or none. `followup_of` is the missed
/// card of the same topic they came from (#73). False when there is no such
/// topic.
pub async fn create_cards(
    pool: &SqlitePool,
    topic_id: i64,
    cards: &[CardEdit],
    followup_of: Option<i64>,
    now: i64,
) -> sqlx::Result<bool> {
    let mut tx = pool.begin().await?;
    for e in cards {
        let r = sqlx::query(
            "INSERT INTO cards (topic_id, question, answer, source, due, created_at, followup_of)
             SELECT id, ?, ?, ?, ?, ?, (SELECT c.id FROM cards c
                                        WHERE c.id = ? AND c.topic_id = topics.id)
             FROM topics WHERE id = ?",
        )
        .bind(&e.question)
        .bind(&e.answer)
        .bind(&e.source)
        .bind(now)
        .bind(now)
        .bind(followup_of)
        .bind(topic_id)
        .execute(&mut *tx)
        .await?;
        if r.rows_affected() != 1 {
            return Ok(false);
        }
    }
    tx.commit().await?;
    Ok(true)
}

/// Changes the text and keeps the schedule. Returns the card's topic, None
/// when there is no such card.
pub async fn update_card(pool: &SqlitePool, id: i64, e: &CardEdit) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(
        "UPDATE cards SET question = ?, answer = ?, source = ? WHERE id = ? RETURNING topic_id",
    )
    .bind(&e.question)
    .bind(&e.answer)
    .bind(&e.source)
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Deletes the card and its reviews. Returns its topic, None when there is
/// no such card.
pub async fn delete_card(pool: &SqlitePool, id: i64) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar("DELETE FROM cards WHERE id = ? RETURNING topic_id")
        .bind(id)
        .fetch_optional(pool)
        .await
}
