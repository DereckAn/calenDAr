mod auth;
mod calendar;
// Used by the admin pages and TV panels from #23 / #24 on; tests until then.
#[allow(dead_code)]
mod tasks;
mod tv;

use std::{env, str::FromStr, sync::Arc};

use askama::Template;
use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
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
    /// None when ADMIN_PIN is empty: admin pages are off.
    admin: Option<Arc<auth::Admin>>,
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = env_or("LISTEN_ADDR", "0.0.0.0:8080");
    let day = DayRange::parse(&env_or("DAY_START", "06:00"), &env_or("DAY_END", "23:00"))?;
    let pool = connect(&env_or("DATABASE_URL", "sqlite://data/calendar.db")).await?;
    let admin = match env_or("ADMIN_PIN", "").as_str() {
        "" => {
            println!("ADMIN_PIN is empty: admin pages are off");
            None
        }
        pin => Some(Arc::new(auth::Admin::new(
            pin,
            &env_or("SESSION_SECRET", ""),
        )?)),
    };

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
    axum::serve(listener, app(AppState { pool, day, admin })).await?;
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
        .route("/login", get(auth::login_form).post(auth::login_submit))
        .route("/logout", post(auth::logout))
        .nest("/admin", admin_routes(state.clone()))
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

/// Everything under /admin needs the PIN session. Routes that change data go
/// here; anything else under /admin is 404 once logged in, 401 before.
fn admin_routes(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/", get(|| page(AdminPage)))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(middleware::from_fn_with_state(state, auth::require_admin))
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
    use axum::http::{HeaderMap, Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    async fn state(admin: bool) -> AppState {
        AppState {
            pool: connect("sqlite::memory:").await.unwrap(),
            day: DayRange::parse("06:00", "23:00").unwrap(),
            admin: admin.then(|| Arc::new(auth::Admin::new("2468", SECRET).unwrap())),
        }
    }

    async fn send(state: &AppState, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let res = app(state.clone()).oneshot(req).await.unwrap();
        let (status, headers) = (res.status(), res.headers().clone());
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn get(path: &str) -> Request<Body> {
        Request::get(path).body(Body::empty()).unwrap()
    }

    fn post_form(path: &str, body: &str) -> Request<Body> {
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    #[tokio::test]
    async fn public_routes_respond() {
        let s = state(true).await;
        assert_eq!(send(&s, get("/api/health")).await.2, "ok");

        let (status, _, tv) = send(&s, get("/tv")).await;
        assert_eq!(status, StatusCode::OK);
        assert!(tv.contains("/static/app.css"));
        assert!(tv.contains(r#"data-start="360" data-end="1380""#));
        assert!(tv.contains("06:00") && tv.contains("23:00"));

        let (status, _, panels) = send(&s, get("/tv/panels")).await;
        assert_eq!(status, StatusCode::OK);
        for id in [r#"id="events""#, r#"id="all-day""#, r#"id="now-next""#] {
            assert!(panels.contains(id), "panels fragment is missing {id}");
            assert!(tv.contains(id), "full page is missing {id}");
        }
        assert!(!panels.contains("<html"), "panels must be a fragment");

        assert_eq!(send(&s, get("/nope")).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn admin_needs_the_pin() {
        let s = state(true).await;

        // Not logged in: pages go to the login form, writes get 401.
        let (status, headers, _) = send(&s, get("/admin")).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], "/login");
        assert_eq!(
            send(&s, post_form("/admin/tasks", "title=x")).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(send(&s, get("/login")).await.0, StatusCode::OK);

        // Wrong PIN.
        let (status, headers, body) = send(&s, post_form("/login", "pin=0000")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(headers.get("set-cookie").is_none());
        assert!(body.contains("Wrong PIN"));

        // Right PIN: HttpOnly, SameSite=Strict session cookie, then /admin works.
        let (status, headers, _) = send(&s, post_form("/login", "pin=2468")).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], "/admin");
        let set = headers["set-cookie"].to_str().unwrap();
        assert!(
            set.contains("HttpOnly") && set.contains("SameSite=Strict"),
            "{set}"
        );
        let cookie = set.split(';').next().unwrap().to_string();

        let with_cookie = |req: Request<Body>| {
            let (mut parts, body) = req.into_parts();
            parts.headers.insert("cookie", cookie.parse().unwrap());
            Request::from_parts(parts, body)
        };
        let (status, _, admin) = send(&s, with_cookie(get("/admin"))).await;
        assert_eq!(status, StatusCode::OK);
        assert!(admin.contains("Admin"));
        assert_eq!(
            send(&s, with_cookie(post_form("/admin/nope", ""))).await.0,
            StatusCode::NOT_FOUND
        );

        // A forged cookie doesn't work.
        let forged = |req: Request<Body>| {
            let (mut parts, body) = req.into_parts();
            parts
                .headers
                .insert("cookie", "calendar_session=9999999999.00".parse().unwrap());
            Request::from_parts(parts, body)
        };
        assert_eq!(
            send(&s, forged(post_form("/admin/tasks", ""))).await.0,
            StatusCode::UNAUTHORIZED
        );

        // Logout clears the cookie.
        let (status, headers, _) = send(&s, post_form("/logout", "")).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(
            headers["set-cookie"]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
    }

    #[tokio::test]
    async fn admin_off_without_a_pin() {
        let s = state(false).await;
        assert_eq!(
            send(&s, get("/admin")).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            send(&s, post_form("/login", "pin=2468")).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            send(&s, get("/tv")).await.0,
            StatusCode::OK,
            "the TV works without admin"
        );
    }
}
