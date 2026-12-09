//! Review history (#40): every day's end-of-day review, and a button to
//! write it again. Behind the PIN guard with the rest of /admin.

use askama::Template;
use axum::{
    Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::NaiveDate;

use crate::{
    AppState,
    admin::{now, server_error, today},
    page,
    review::{self, Review},
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/history", get(list))
        .route("/history/{date}", get(day_page))
        .route("/history/{date}/review", post(write))
}

/// A past or today's date from the URL; None for anything else.
fn day(date: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .ok()
        .filter(|d| *d <= today())
}

#[derive(Template)]
#[template(path = "history.html")]
struct ListPage {
    reviews: Vec<Review>,
    /// Today, when it has no review yet.
    today: Option<String>,
}

async fn list(State(s): State<AppState>) -> Response {
    let reviews = match review::history(&s.pool).await {
        Ok(r) => r,
        Err(e) => return server_error(e),
    };
    let date = today();
    page(ListPage {
        today: (!reviews.iter().any(|r| r.date == date)).then(|| date.to_string()),
        reviews,
    })
    .await
}

#[derive(Template)]
#[template(path = "review.html")]
struct DayPage {
    date: String,
    label: String,
    review: Option<Review>,
    ai: bool,
}

async fn day_page(State(s): State<AppState>, Path(date): Path<String>) -> Response {
    let Some(d) = day(&date) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match review::get(&s.pool, d).await {
        Ok(review) => {
            page(DayPage {
                date: d.to_string(),
                label: d.format("%a %d %b %Y").to_string(),
                review,
                ai: s.ai.is_some(),
            })
            .await
        }
        Err(e) => server_error(e),
    }
}

/// Builds the day's stats again and asks Claude again; replaces the stored review.
async fn write(State(s): State<AppState>, Path(date): Path<String>) -> Response {
    let Some(d) = day(&date) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match review::generate(&s.pool, s.ai.as_deref(), d, now()).await {
        Ok(_) => Redirect::to(&format!("/admin/history/{d}")).into_response(),
        Err(e) => server_error(e),
    }
}
