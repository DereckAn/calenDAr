mod calendar;
// Used by the admin pages and TV panels from #23 / #24 on; tests until then.
#[allow(dead_code)]
mod tasks;
mod tv;

use std::{env, str::FromStr};

use askama::Template;
use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use tv::{DayRange, Panels, TvPage, TvPanels};

#[derive(Template)]
#[template(path = "admin.html")]
struct AdminPage;

#[derive(Clone)]
struct AppState {
    pool: SqlitePool,
    day: DayRange,
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = env_or("LISTEN_ADDR", "0.0.0.0:8080");
    let day = DayRange::parse(&env_or("DAY_START", "06:00"), &env_or("DAY_END", "23:00"))?;
    let pool = connect(&env_or("DATABASE_URL", "sqlite://data/calendar.db")).await?;

    let ics_urls: Vec<String> = env_or("CALENDAR_ICS_URLS", "")
        .split(',')
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .collect();
    if ics_urls.is_empty() {
        println!("CALENDAR_ICS_URLS is empty: calendar sync is off");
    } else {
        calendar::spawn_sync(pool.clone(), ics_urls);
    }

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("calenDAr listening on http://{addr}");
    axum::serve(listener, app(AppState { pool, day })).await?;
    Ok(())
}

/// Opens (and creates if missing) the SQLite database, then runs migrations.
async fn connect(url: &str) -> Result<SqlitePool, Box<dyn std::error::Error>> {
    let opts = SqliteConnectOptions::from_str(url)?.create_if_missing(true);
    if let Some(dir) = opts
        .get_filename()
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
    {
        std::fs::create_dir_all(dir)?;
    }
    // Each connection to an in-memory database is a separate database (tests).
    let max = if url.contains(":memory:") { 1 } else { 4 };
    let pool = SqlitePoolOptions::new()
        .max_connections(max)
        .connect_with(opts)
        .await?;
    sqlx::migrate!().run(&pool).await?;
    Ok(pool)
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/tv", get(tv_page))
        .route("/tv/panels", get(tv_panels))
        .route("/admin", get(|| page(AdminPage)))
        .route("/api/health", get(health))
        // Embedded so the deploy stays a single binary.
        .route(
            "/static/app.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../static/app.css"),
                )
            }),
        )
        .with_state(state)
}

async fn page(t: impl Template) -> Response {
    match t.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn tv_page(State(s): State<AppState>) -> Response {
    match calendar::today(&s.pool).await {
        Ok(events) => page(TvPage::new(s.day, &events, now())).await,
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn tv_panels(State(s): State<AppState>) -> Response {
    match calendar::today(&s.pool).await {
        Ok(events) => {
            page(TvPanels {
                p: Panels::new(s.day, &events, now()),
            })
            .await
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

async fn health(State(s): State<AppState>) -> (StatusCode, &'static str) {
    match sqlx::query("SELECT 1").execute(&s.pool).await {
        Ok(_) => (StatusCode::OK, "ok"),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "db unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn get_body(path: &str) -> (StatusCode, String) {
        let pool = connect("sqlite::memory:").await.unwrap();
        let day = DayRange::parse("06:00", "23:00").unwrap();
        let res = app(AppState { pool, day })
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    #[tokio::test]
    async fn routes_respond() {
        assert_eq!(get_body("/api/health").await, (StatusCode::OK, "ok".into()));

        let (status, tv) = get_body("/tv").await;
        assert_eq!(status, StatusCode::OK);
        assert!(tv.contains("/static/app.css"));
        assert!(tv.contains(r#"data-start="360" data-end="1380""#));
        assert!(tv.contains("06:00") && tv.contains("23:00"));

        let (status, panels) = get_body("/tv/panels").await;
        assert_eq!(status, StatusCode::OK);
        for id in [r#"id="events""#, r#"id="all-day""#, r#"id="now-next""#] {
            assert!(panels.contains(id), "panels fragment is missing {id}");
            assert!(tv.contains(id), "full page is missing {id}");
        }
        assert!(!panels.contains("<html"), "panels must be a fragment");

        let (status, admin) = get_body("/admin").await;
        assert_eq!(status, StatusCode::OK);
        assert!(admin.contains("Admin"));

        assert_eq!(get_body("/nope").await.0, StatusCode::NOT_FOUND);
    }
}
