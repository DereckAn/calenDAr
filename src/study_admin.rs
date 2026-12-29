//! Phone pages for study topics and cards (#26): add, edit and delete; and
//! rating the card that's on the TV (#29); and cards the AI drafts from notes (#30) or after a miss (#73).
//! Behind the PIN guard with the rest of /admin.

use askama::Template;
use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use rs_fsrs::Rating;
use serde::Deserialize;

use crate::{
    AppState,
    admin::{bad_request, now, server_error, today},
    calendar::local_midnight,
    card_drafts::{self, Draft, FollowUp},
    mastery::{self, Standing},
    page,
    routine_admin::hex_color,
    srs,
    study::{self, Card, CardEdit, Topic, TopicEdit},
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/study", get(list).post(create_topic))
        .route("/study/{id}", get(topic_page).post(save_topic))
        .route("/study/{id}/delete", post(delete_topic))
        .route("/study/{id}/cards", post(create_card))
        .route("/study/{id}/drafts", get(notes_page).post(draft_cards))
        .route("/study/{id}/drafts/save", post(save_drafts))
        .route("/review", get(review_page).post(rate))
        .route("/cards/{id}", get(card_page).post(save_card))
        .route("/cards/{id}/delete", post(delete_card))
        .route("/cards/{id}/followups", post(follow_ups))
}

fn to_topic(id: i64) -> Response {
    Redirect::to(&format!("/admin/study/{id}")).into_response()
}

fn not_found() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

// ---------- topics ----------

#[derive(Template)]
#[template(path = "study.html")]
struct ListPage {
    topics: Vec<(Topic, Standing)>,
    /// Cards to ask now, new ones up to today's limit.
    due: usize,
}

async fn list(State(s): State<AppState>) -> Response {
    let midnight = local_midnight(today()).timestamp();
    match (
        topics_with_standing(&s).await,
        srs::queue(&s.pool, now(), midnight, s.study.new_per_day).await,
    ) {
        (Ok(topics), Ok(queue)) => {
            let due = queue.len();
            page(ListPage { topics, due }).await
        }
        (Err(e), _) | (_, Err(e)) => server_error(e),
    }
}

async fn topics_with_standing(s: &AppState) -> sqlx::Result<Vec<(Topic, Standing)>> {
    let mut standings = mastery::standings(&s.pool, now()).await?;
    Ok(study::topics(&s.pool)
        .await?
        .into_iter()
        .filter_map(|t| {
            let at = standings.iter().position(|x| x.topic_id == t.id)?;
            Some((t, standings.swap_remove(at)))
        })
        .collect())
}

/// A ticked checkbox arrives as "on", an unticked one not at all.
#[derive(Deserialize, Default)]
#[serde(default)]
struct TopicForm {
    name: String,
    color: String,
    active: Option<String>,
}

fn topic_name(raw: &str) -> Result<String, String> {
    text(raw, 80)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| "A topic needs a name of up to 80 characters".into())
}

/// Only the name: the color can wait, and the topic's page is where cards
/// are added next.
async fn create_topic(State(s): State<AppState>, Form(f): Form<TopicForm>) -> Response {
    let name = match topic_name(&f.name) {
        Ok(n) => n,
        Err(msg) => return bad_request(&msg),
    };
    match study::create_topic(&s.pool, &name, now()).await {
        Ok(id) => to_topic(id),
        Err(e) => server_error(e),
    }
}

#[derive(Template)]
#[template(path = "study_topic.html")]
struct TopicPage {
    topic: Topic,
    cards: Vec<Card>,
}

async fn topic_page(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match (
        study::topic(&s.pool, id).await,
        study::cards(&s.pool, id).await,
    ) {
        (Ok(Some(topic)), Ok(cards)) => page(TopicPage { topic, cards }).await,
        (Ok(None), _) => not_found(),
        (Err(e), _) | (_, Err(e)) => server_error(e),
    }
}

async fn save_topic(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<TopicForm>,
) -> Response {
    let edit = match (topic_name(&f.name), hex_color(&f.color)) {
        (Ok(name), Ok(color)) => TopicEdit {
            name,
            color,
            active: f.active.is_some(),
        },
        (Err(msg), _) | (_, Err(msg)) => return bad_request(&msg),
    };
    match study::update_topic(&s.pool, id, &edit).await {
        Ok(true) => to_topic(id),
        Ok(false) => not_found(),
        Err(e) => server_error(e),
    }
}

async fn delete_topic(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match study::delete_topic(&s.pool, id).await {
        Ok(true) => Redirect::to("/admin/study").into_response(),
        Ok(false) => not_found(),
        Err(e) => server_error(e),
    }
}

// ---------- cards ----------

#[derive(Deserialize, Default)]
#[serde(default)]
struct CardForm {
    question: String,
    answer: String,
    source: String,
}

/// Trimmed text of up to `max` characters, None when longer. Browsers send
/// line breaks as CRLF but count them as one towards maxlength.
fn text(raw: &str, max: usize) -> Option<String> {
    let t = raw.replace("\r\n", "\n").trim().to_string();
    (t.chars().count() <= max).then_some(t)
}

/// Validates the form at the trust boundary.
fn parse_card(f: &CardForm) -> Result<CardEdit, String> {
    let required = |raw, max| text(raw, max).filter(|t| !t.is_empty());
    Ok(CardEdit {
        question: required(&f.question, 500)
            .ok_or("A card needs a question of up to 500 characters")?,
        answer: required(&f.answer, 2000)
            .ok_or("A card needs an answer of up to 2000 characters")?,
        source: card_source(&f.source)?,
    })
}

fn card_source(raw: &str) -> Result<String, String> {
    text(raw, 200).ok_or_else(|| "The source can be up to 200 characters".into())
}

async fn create_card(
    State(s): State<AppState>,
    Path(topic): Path<i64>,
    Form(f): Form<CardForm>,
) -> Response {
    let edit = match parse_card(&f) {
        Ok(e) => e,
        Err(msg) => return bad_request(&msg),
    };
    match study::create_cards(&s.pool, topic, &[edit], None, now()).await {
        Ok(true) => to_topic(topic),
        Ok(false) => not_found(),
        Err(e) => server_error(e),
    }
}

#[derive(Template)]
#[template(path = "study_card.html")]
struct CardPage {
    card: Card,
}

async fn card_page(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match study::card(&s.pool, id).await {
        Ok(Some(card)) => page(CardPage { card }).await,
        Ok(None) => not_found(),
        Err(e) => server_error(e),
    }
}

async fn save_card(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<CardForm>,
) -> Response {
    let edit = match parse_card(&f) {
        Ok(e) => e,
        Err(msg) => return bad_request(&msg),
    };
    match study::update_card(&s.pool, id, &edit).await {
        Ok(Some(topic)) => to_topic(topic),
        Ok(None) => not_found(),
        Err(e) => server_error(e),
    }
}

async fn delete_card(State(s): State<AppState>, Path(id): Path<i64>) -> Response {
    match study::delete_card(&s.pool, id).await {
        Ok(Some(topic)) => to_topic(topic),
        Ok(None) => not_found(),
        Err(e) => server_error(e),
    }
}

// ---------- cards from notes (#30) ----------

/// The notes form; above it the drafts, once there are any. They live only on
/// this page until they're saved.
#[derive(Template)]
#[template(path = "study_drafts.html")]
struct DraftsPage {
    topic: Topic,
    notes: String,
    source: String,
    drafts: Vec<Draft>,
    error: Option<String>,
}

async fn find_topic(s: &AppState, id: i64) -> Result<Topic, Response> {
    match study::topic(&s.pool, id).await {
        Ok(Some(t)) => Ok(t),
        Ok(None) => Err(not_found()),
        Err(e) => Err(server_error(e)),
    }
}

async fn notes_page(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, Response> {
    let off = card_drafts::off(s.ai.as_deref());
    Ok(page(DraftsPage {
        topic: find_topic(&s, id).await?,
        notes: String::new(),
        source: String::new(),
        drafts: Vec::new(),
        error: off,
    })
    .await)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct NotesForm {
    notes: String,
    source: String,
}

async fn draft_cards(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(f): Form<NotesForm>,
) -> Result<Response, Response> {
    let notes = text(&f.notes, 20_000)
        .filter(|n| !n.is_empty())
        .ok_or_else(|| bad_request("Paste notes of up to 20000 characters"))?;
    let source = card_source(&f.source).map_err(|msg| bad_request(&msg))?;
    let topic = find_topic(&s, id).await?;
    let known = questions(&s, id).await?;
    let (drafts, error) =
        match card_drafts::write(s.ai.as_deref(), &topic.name, &notes, &known).await {
            Ok(drafts) => (drafts, None),
            Err(msg) => (Vec::new(), Some(msg)),
        };
    Ok(page(DraftsPage {
        topic,
        notes,
        source,
        drafts,
        error,
    })
    .await)
}

/// The questions a topic already has, newest first.
async fn questions(s: &AppState, topic: i64) -> Result<Vec<String>, Response> {
    let cards = study::cards(&s.pool, topic).await.map_err(server_error)?;
    Ok(cards.into_iter().map(|c| c.question).collect())
}

/// Explains a card I missed and drafts more questions on its idea (#73).
#[derive(Template)]
#[template(path = "study_followups.html")]
struct FollowUpsPage {
    topic: Topic,
    card: Card,
    result: Result<FollowUp, String>,
}

async fn follow_ups(State(s): State<AppState>, Path(id): Path<i64>) -> Result<Response, Response> {
    let card = study::card(&s.pool, id)
        .await
        .map_err(server_error)?
        .ok_or_else(not_found)?;
    let topic = find_topic(&s, card.topic_id).await?;
    let known = questions(&s, topic.id).await?;
    let result = card_drafts::follow_up(s.ai.as_deref(), &topic.name, &card, &known).await;
    Ok(page(FollowUpsPage {
        topic,
        card,
        result,
    })
    .await)
}

/// The ticked cards of the drafts form, which sends its fields in order: the
/// source, then per card "keep" (only when ticked), question and answer.
fn kept(fields: Vec<(String, String)>) -> Result<Vec<CardEdit>, String> {
    let (mut cards, mut card, mut keep) = (Vec::new(), CardForm::default(), false);
    for (name, value) in fields {
        match name.as_str() {
            "source" => card.source = value,
            "keep" => keep = true,
            "question" => card.question = value,
            "answer" => {
                card.answer = value;
                if std::mem::take(&mut keep) {
                    cards.push(parse_card(&card)?);
                }
            }
            _ => {}
        }
    }
    if cards.is_empty() {
        return Err("Tick the cards to keep".into());
    }
    Ok(cards)
}

async fn save_drafts(
    State(s): State<AppState>,
    Path(id): Path<i64>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    // Sent with the follow-ups on a missed card (#73).
    let missed = fields
        .iter()
        .find(|(name, _)| name == "followup_of")
        .and_then(|(_, v)| v.parse().ok());
    let cards = match kept(fields) {
        Ok(c) => c,
        Err(msg) => return bad_request(&msg),
    };
    match study::create_cards(&s.pool, id, &cards, missed, now()).await {
        Ok(true) if missed.is_some() => Redirect::to("/admin/review").into_response(),
        Ok(true) => to_topic(id),
        Ok(false) => not_found(),
        Err(e) => server_error(e),
    }
}

// ---------- rating (#29) ----------

#[derive(Template)]
#[template(path = "study_review.html")]
struct ReviewPage {
    shown: Option<srs::Shown>,
    /// The card I just rated Again, to offer an explanation (#73).
    missed: Option<Card>,
}

#[derive(Deserialize)]
struct ReviewQuery {
    missed: Option<i64>,
}

/// The card that's on the TV now.
async fn review_page(State(s): State<AppState>, Query(q): Query<ReviewQuery>) -> Response {
    let midnight = local_midnight(today()).timestamp();
    let missed = match q.missed {
        Some(id) => match study::card(&s.pool, id).await {
            Ok(card) => card,
            Err(e) => return server_error(e),
        },
        None => None,
    };
    match s.study.current(&s.pool, now(), midnight).await {
        Ok(shown) => page(ReviewPage { shown, missed }).await,
        Err(e) => server_error(e),
    }
}

#[derive(Deserialize)]
struct RatingForm {
    card: i64,
    rating: u8,
}

/// Rates the card I was looking at, even if the TV has moved on since. One
/// that's gone or already rated changes nothing: on to the next.
async fn rate(State(s): State<AppState>, Form(f): Form<RatingForm>) -> Response {
    let rating = match f.rating {
        1 => Rating::Again,
        2 => Rating::Hard,
        3 => Rating::Good,
        4 => Rating::Easy,
        _ => return bad_request("Rate a card from 1 to 4"),
    };
    match srs::rate(&s.pool, f.card, rating, now()).await {
        Ok(_) if rating == Rating::Again => {
            Redirect::to(&format!("/admin/review?missed={}", f.card)).into_response()
        }
        Ok(_) => Redirect::to("/admin/review").into_response(),
        Err(e) => server_error(e),
    }
}
