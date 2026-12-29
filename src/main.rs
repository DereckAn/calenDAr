mod admin;
mod ai;
mod auth;
mod backup;
mod calendar;
mod card_drafts;
mod mastery;
mod plan_admin;
mod planner;
mod review;
mod review_admin;
mod routine;
mod routine_admin;
mod srs;
mod study;
mod study_admin;
mod tasks;
mod tv;

use std::{env, str::FromStr, sync::Arc};

use askama::Template;
use axum::{
    Router,
    extract::State,
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use chrono::Datelike;
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use tv::{DayRange, Night, Panels, Today, TvPage, TvPanels};

#[derive(Clone)]
struct AppState {
    pool: SqlitePool,
    day: DayRange,
    /// When the TV page is dim or black.
    night: Night,
    /// None when ADMIN_PIN is empty: admin pages are off.
    admin: Option<Arc<auth::Admin>>,
    /// None without an AI key: no AI planning, and reviews show
    /// stats only.
    ai: Option<Arc<ai::Ai>>,
    /// When the end-of-day review is written and shown on the TV.
    review_at: chrono::NaiveTime,
    /// The study card on the TV, and how many new ones to ask a day.
    study: Arc<srs::Rotation>,
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Local runs: read .env if there is one. Variables already set win, so
    // the laptop's systemd EnvironmentFile is never overridden.
    match dotenvy::dotenv() {
        Ok(path) => println!("loaded {}", path.display()),
        Err(e) if e.not_found() => {}
        Err(e) => return Err(format!(".env: {e}").into()),
    }
    let addr = env_or("LISTEN_ADDR", "0.0.0.0:8080");
    let day = DayRange::parse(&env_or("DAY_START", "06:00"), &env_or("DAY_END", "23:00"))?;
    let night = Night::parse(
        &env_or("TV_DIM_FROM", "21:00"),
        &env_or("TV_DIM_TO", "07:00"),
        &env_or("TV_ON", "06:30"),
        &env_or("TV_OFF", "23:00"),
    )?;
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

    let backups = backup::Backups::new(&pool, &env_or("BACKUP_DIR", ""));
    println!("nightly backups: {}", backups.dir().display());
    backup::spawn(pool.clone(), backups);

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

    let review_at = chrono::NaiveTime::parse_from_str(&env_or("DAY_REVIEW_AT", "22:00"), "%H:%M")
        .map_err(|e| format!("DAY_REVIEW_AT: {e}"))?;
    let study = Arc::new(srs::Rotation::parse(
        &env_or("STUDY_NEW_PER_DAY", "10"),
        &env_or("STUDY_ROTATE_MIN", "10"),
        &env_or("STUDY_REVEAL_SEC", "20"),
    )?);
    let ai = ai::Ai::from_env(|name| env_or(name, "")).map(Arc::new);
    match &ai {
        Some(ai) => println!("AI: {}", ai.describe()),
        None => println!("no AI key: no AI planning, and the day review shows stats only"),
    }
    review::spawn(pool.clone(), ai.clone(), review_at);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    println!("calenDAr listening on http://{addr}");
    let state = AppState {
        pool,
        day,
        night,
        admin,
        ai,
        review_at,
        study,
    };
    axum::serve(listener, app(state)).await?;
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
        .route("/tv/study", get(tv_study))
        .route("/login", get(auth::login_form).post(auth::login_submit))
        .route("/logout", post(auth::logout))
        .nest("/admin", admin::routes(state.clone()))
        .route("/api/health", get(health))
        // Embedded so the deploy stays a single binary. Public: browsers fetch
        // the manifest and icon without cookies.
        .route(
            "/static/app.css",
            get(|| asset("text/css", include_str!("../static/app.css"))),
        )
        .route(
            "/static/icon.svg",
            get(|| asset("image/svg+xml", include_str!("../static/icon.svg"))),
        )
        .route(
            "/manifest.webmanifest",
            get(|| {
                asset(
                    "application/manifest+json",
                    include_str!("../static/manifest.webmanifest"),
                )
            }),
        )
        .with_state(state)
}

async fn asset(content_type: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, content_type)], body).into_response()
}

async fn page(t: impl Template) -> Response {
    match t.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Today's events, tasks and projects for the TV.
async fn tv_data(s: &AppState) -> Result<Panels, sqlx::Error> {
    let local = chrono::Local::now();
    let date = local.date_naive();
    // The evening review replaces the board from DAY_REVIEW_AT to midnight.
    let review = if local.time() >= s.review_at {
        review::get(&s.pool, date).await?
    } else {
        None
    };
    let events = calendar::today(&s.pool).await?;
    let tasks = tasks::today(&s.pool, date).await?;
    let projects = tasks::progress(&s.pool).await?;
    let doing = tasks::doing(&s.pool).await?;
    let routine = routine::for_weekday(&s.pool, date.weekday()).await?;
    let now = now();
    let study = study_card(s, now, date).await?;
    Ok(Panels::new(
        s.day,
        date,
        now,
        Today {
            events,
            tasks,
            projects,
            doing,
            routine,
            review,
            study,
        },
    ))
}

async fn study_card(
    s: &AppState,
    now: i64,
    date: chrono::NaiveDate,
) -> sqlx::Result<Option<srs::Shown>> {
    let midnight = calendar::local_midnight(date).timestamp();
    s.study.current(&s.pool, now, midnight).await
}

/// Just the id of the study card that should be on, empty for none. The TV
/// asks every few seconds, to move on soon after I rate one (#29).
async fn tv_study(State(s): State<AppState>) -> Response {
    match study_card(&s, now(), chrono::Local::now().date_naive()).await {
        Ok(shown) => shown
            .map_or_else(String::new, |s| s.card.id.to_string())
            .into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn tv_page(State(s): State<AppState>) -> Response {
    match tv_data(&s).await {
        Ok(p) => page(TvPage::new(s.day, s.night, p)).await,
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn tv_panels(State(s): State<AppState>) -> Response {
    match tv_data(&s).await {
        Ok(p) => page(TvPanels { p }).await,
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
            night: Night::parse("21:00", "07:00", "06:30", "23:00").unwrap(),
            admin: admin.then(|| Arc::new(auth::Admin::new("2468", SECRET).unwrap())),
            ai: None,
            // Always evening, so a stored review shows on the TV.
            review_at: chrono::NaiveTime::MIN,
            study: Arc::new(srs::Rotation::parse("10", "10", "20").unwrap()),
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
        assert!(tv.contains(r#"data-dim="1260 420" data-dark="1380 390""#));
        assert!(
            tv.contains(">06<") && tv.contains(">23<"),
            "strip hour labels"
        );

        let (status, _, panels) = send(&s, get("/tv/panels")).await;
        assert_eq!(status, StatusCode::OK);
        for id in [
            r#"id="tv-rows""#,
            r#"id="strip-blocks""#,
            r#"id="all-day""#,
            r#"id="projects""#,
            r#"id="routine-blocks""#,
            r#"id="routine""#,
            r#"id="review""#,
            r#"id="study""#,
        ] {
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
        assert!(admin.contains("Departures"));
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

    /// Logs in and returns the `cookie` header value.
    async fn login(s: &AppState) -> String {
        let (_, headers, _) = send(s, post_form("/login", "pin=2468")).await;
        let set = headers["set-cookie"].to_str().unwrap();
        set.split(';').next().unwrap().to_string()
    }

    fn authed(mut req: Request<Body>, cookie: &str) -> Request<Body> {
        req.headers_mut().insert("cookie", cookie.parse().unwrap());
        req
    }

    #[tokio::test]
    async fn tasks_from_the_phone() {
        let s = state(true).await;
        let c = login(&s).await;

        // Quick add (default horizon: today) lands in Today.
        let (status, headers, _) =
            send(&s, authed(post_form("/admin/tasks", "title=Dentist"), &c)).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], "/admin");
        // ...and on the TV's next refresh.
        let panels = send(&s, get("/tv/panels")).await.2;
        assert!(panels.contains("Dentist") && panels.contains("READY"));
        send(
            &s,
            authed(
                post_form("/admin/tasks", "title=Write+README&horizon=week"),
                &c,
            ),
        )
        .await;
        let (_, _, page) = send(&s, authed(get("/admin"), &c)).await;
        let (today, week) = (
            page.find("<h2>Today</h2>").unwrap(),
            page.find("<h2>This week</h2>").unwrap(),
        );
        let (dentist, readme) = (
            page.find("Dentist").unwrap(),
            page.find("Write README").unwrap(),
        );
        assert!(
            today < dentist && dentist < week && week < readme,
            "grouped by horizon"
        );

        // Bad input is refused.
        assert_eq!(
            send(&s, authed(post_form("/admin/tasks", "title=+++"), &c))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            send(
                &s,
                authed(post_form("/admin/tasks", "title=x&horizon=yesterday"), &c)
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );

        // Edit: page, save with a project and a time, bad duration refused.
        let (status, _, edit) = send(&s, authed(get("/admin/tasks/1"), &c)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(edit.contains(r#"value="Dentist""#));
        let form =
            "title=Dentist&horizon=today&scheduled=2030-01-02T16:00&duration=60&project=Health";
        assert_eq!(
            send(&s, authed(post_form("/admin/tasks/1", form), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let t = tasks::get(&s.pool, 1).await.unwrap().unwrap();
        assert_eq!(
            (t.project.as_deref(), t.duration_min),
            (Some("Health"), Some(60))
        );
        assert_eq!(
            t.horizon_date.as_deref(),
            Some("2030-01-02"),
            "scheduled day becomes its day"
        );
        assert_eq!(
            send(
                &s,
                authed(
                    post_form("/admin/tasks/1", "title=Dentist&horizon=today&duration=0"),
                    &c
                )
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );

        // Doing now (#25): start on the phone, the TV shows it with a timer.
        assert_eq!(
            send(&s, authed(post_form("/admin/tasks/2/start", ""), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let panels = send(&s, get("/tv/panels")).await.2;
        assert!(panels.contains(r#"id="doing""#) && panels.contains("data-since="));
        assert!(
            panels.contains("Write README"),
            "a week task shows in the box too"
        );
        let page = send(&s, authed(get("/admin"), &c)).await.2;
        assert!(page.contains(r#"action="/admin/stop""#), "stop button");
        send(&s, authed(post_form("/admin/stop", ""), &c)).await;
        let panels = send(&s, get("/tv/panels")).await.2;
        assert!(!panels.contains("data-since="), "stopped");
        assert_eq!(
            send(&s, authed(post_form("/admin/tasks/99/start", ""), &c))
                .await
                .0,
            StatusCode::NOT_FOUND
        );

        // Tap to complete, then delete; missing tasks are 404.
        assert_eq!(
            send(&s, authed(post_form("/admin/tasks/2/toggle", ""), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            tasks::get(&s.pool, 2).await.unwrap().unwrap().status,
            "done"
        );
        assert_eq!(
            send(&s, authed(post_form("/admin/tasks/2/delete", ""), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            send(&s, authed(get("/admin/tasks/2"), &c)).await.0,
            StatusCode::NOT_FOUND
        );

        // None of it works without the cookie.
        assert_eq!(
            send(&s, post_form("/admin/tasks/1/delete", "")).await.0,
            StatusCode::UNAUTHORIZED
        );
        assert!(tasks::get(&s.pool, 1).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn day_review() {
        let s = state(true).await;
        let c = login(&s).await;
        let today = chrono::Local::now().date_naive();
        assert_eq!(
            send(&s, get("/admin/history")).await.0,
            StatusCode::SEE_OTHER
        );

        // No review yet: the TV keeps its board, History offers one.
        let panels = send(&s, get("/tv/panels")).await.2;
        assert!(panels.contains(r#"id="review" aria-label="Today's review" hidden"#));
        let page = send(&s, authed(get("/admin/history"), &c)).await.2;
        assert!(page.contains("Review today now") && page.contains("No reviews yet"));

        // A block timed and noted, a task landed with a note.
        let block = "name=Reading&color=%2300aaff&mon=on&tue=on&wed=on&thu=on&fri=on&sat=on&sun=on\
                     &start_time=00:00&duration=1440&active=on";
        send(&s, authed(post_form("/admin/routine", block), &c)).await;
        send(&s, authed(post_form("/admin/blocks/1/start", ""), &c)).await;
        send(&s, authed(post_form("/admin/stop", ""), &c)).await;
        send(
            &s,
            authed(post_form("/admin/blocks/1/note", "text=Two+chapters"), &c),
        )
        .await;
        send(
            &s,
            authed(post_form("/admin/tasks", "title=Ship+review"), &c),
        )
        .await;
        send(
            &s,
            authed(post_form("/admin/tasks/1/toggle", "text=Done+at+last"), &c),
        )
        .await;

        let (status, headers, _) = send(
            &s,
            authed(post_form(&format!("/admin/history/{today}/review"), ""), &c),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(
            headers["location"],
            format!("/admin/history/{today}").as_str()
        );
        let page = send(&s, authed(get(&format!("/admin/history/{today}")), &c))
            .await
            .2;
        for want in [
            "Reading",
            "Two chapters",
            "Ship review",
            "Done at last",
            "1 of 1 tasks landed",
            "Set AI_API_KEY or ANTHROPIC_API_KEY for a written review.",
            "Regenerate",
        ] {
            assert!(page.contains(want), "{want} missing: {page}");
        }
        let page = send(&s, authed(get("/admin/history"), &c)).await.2;
        assert!(!page.contains("Review today now") && page.contains("STATS"));

        // In the evening the TV shows it in place of the board.
        let panels = send(&s, get("/tv/panels")).await.2;
        assert!(panels.contains(r#"id="review" aria-label="Today's review">"#));
        assert!(panels.contains("Reading") && panels.contains("1 of 1 tasks landed"));
        let tv = send(&s, get("/tv")).await.2;
        assert!(tv.contains(r#"class="tv-review""#));

        // Only real dates up to today.
        for path in ["/admin/history/2999-01-01", "/admin/history/nope"] {
            assert_eq!(
                send(&s, authed(get(path), &c)).await.0,
                StatusCode::NOT_FOUND
            );
            let post = post_form(&format!("{path}/review"), "");
            assert_eq!(send(&s, authed(post, &c)).await.0, StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn routine_from_the_phone() {
        let s = state(true).await;
        let c = login(&s).await;

        // Behind the PIN like the rest of /admin.
        assert_eq!(
            send(&s, get("/admin/routine")).await.0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            send(&s, post_form("/admin/routine/example", "")).await.0,
            StatusCode::UNAUTHORIZED
        );

        // Empty: offers the example routine; loading it twice adds it once.
        let (status, _, page) = send(&s, authed(get("/admin/routine"), &c)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("Load example routine"));
        for _ in 0..2 {
            let (status, headers, _) =
                send(&s, authed(post_form("/admin/routine/example", ""), &c)).await;
            assert_eq!(status, StatusCode::SEE_OTHER);
            assert_eq!(headers["location"], "/admin/routine");
        }
        let page = send(&s, authed(get("/admin/routine"), &c)).await.2;
        assert_eq!(page.matches("Weekdays").count(), 6);
        assert!(!page.contains("overlap"), "the example doesn't overlap");

        // A new block that overlaps Gym (07:30-09:00) on Monday is warned about.
        assert_eq!(
            send(&s, authed(get("/admin/routine/new"), &c)).await.0,
            StatusCode::OK
        );
        let form = "name=Swim&color=%2300aaff&mon=on&start_time=08:00&duration=30&active=on";
        assert_eq!(
            send(&s, authed(post_form("/admin/routine", form), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let page = send(&s, authed(get("/admin/routine"), &c)).await.2;
        assert!(page.contains("Gym and Swim overlap on Mon"), "{page}");

        // Edit it: move it, pause it; paused blocks don't overlap.
        let (status, _, edit) = send(&s, authed(get("/admin/routine/7"), &c)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(edit.contains(r#"value="Swim""#) && edit.contains(r#"name="mon" checked"#));
        let form = "name=Swim&color=%2300aaff&sat=on&start_time=08:00&duration=30";
        assert_eq!(
            send(&s, authed(post_form("/admin/routine/7", form), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let page = send(&s, authed(get("/admin/routine"), &c)).await.2;
        assert!(page.contains("paused") && !page.contains("overlap"));

        // Bad input is refused; missing blocks are 404.
        let no_days = "name=Swim&color=%2300aaff&start_time=08:00&duration=30";
        assert_eq!(
            send(&s, authed(post_form("/admin/routine", no_days), &c))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            send(&s, authed(get("/admin/routine/99"), &c)).await.0,
            StatusCode::NOT_FOUND
        );

        // The TV shows today's active blocks, and the one running now.
        let today = routine::day_code(chrono::Local::now().weekday());
        let form = format!(
            "name=All+day&color=%2300aaff&{today}=on&start_time=00:00&duration=1440&active=on"
        );
        send(&s, authed(post_form("/admin/routine", &form), &c)).await;
        let panels = send(&s, get("/tv/panels")).await.2;
        assert!(
            panels.contains("Routine · now") && panels.contains("All day"),
            "{panels}"
        );
        assert!(panels.contains("strip-rblock") && panels.contains("--c: #00aaff"));
        assert!(!panels.contains(">Swim<"), "paused blocks stay off the TV");

        // Doing a block (#39): start it, the TV shows it in flight, Stop asks
        // for a note on its page, the note is saved with it.
        assert_eq!(
            send(&s, authed(post_form("/admin/blocks/8/start", ""), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        let panels = send(&s, get("/tv/panels")).await.2;
        assert!(panels.contains(r#"id="doing""#) && panels.contains(">All day<"));
        let page = send(&s, authed(get("/admin"), &c)).await.2;
        assert!(page.contains(r#"href="/admin/blocks/8""#) && page.contains("IN FLIGHT"));
        let (status, headers, _) = send(&s, authed(post_form("/admin/stop", ""), &c)).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], "/admin/blocks/8");
        let (status, _, block) = send(&s, authed(get("/admin/blocks/8"), &c)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(block.contains("What did you do / learn?") && block.contains("autofocus"));
        assert!(
            send(&s, authed(get("/admin"), &c))
                .await
                .2
                .contains("All day · LANDED"),
            "Departures asks too"
        );
        assert_eq!(
            send(&s, authed(post_form("/admin/blocks/8/note", "text=+"), &c))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
        send(
            &s,
            authed(post_form("/admin/blocks/8/note", "text=Read+ch.+4"), &c),
        )
        .await;
        let block = send(&s, authed(get("/admin/blocks/8"), &c)).await.2;
        assert!(block.contains("Read ch. 4") && !block.contains("autofocus"));
        assert!(
            !send(&s, authed(get("/admin"), &c))
                .await
                .2
                .contains("All day · LANDED")
        );

        // Landing a task can carry a note; un-landing it doesn't add one.
        send(&s, authed(post_form("/admin/tasks", "title=Fix+bug"), &c)).await;
        let task_notes = || async {
            sqlx::query_scalar::<_, String>("SELECT text FROM daily_notes WHERE task_id = 1")
                .fetch_all(&s.pool)
                .await
                .unwrap()
        };
        for _ in 0..2 {
            send(
                &s,
                authed(post_form("/admin/tasks/1/toggle", "text=Off+by+one"), &c),
            )
            .await;
        }
        assert_eq!(task_notes().await, ["Off by one"]);

        // Skipped today shows as CANCELLED.
        send(&s, authed(post_form("/admin/blocks/8/skip", ""), &c)).await;
        assert!(
            send(&s, authed(get("/admin"), &c))
                .await
                .2
                .contains("CANCELLED")
        );
        for path in [
            "/admin/blocks/99/start",
            "/admin/blocks/99/skip",
            "/admin/blocks/99/note",
        ] {
            assert_eq!(
                send(&s, authed(post_form(path, "text=x"), &c)).await.0,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }

        // Delete.
        assert_eq!(
            send(&s, authed(post_form("/admin/routine/7/delete", ""), &c))
                .await
                .0,
            StatusCode::SEE_OTHER
        );
        assert!(
            !send(&s, authed(get("/admin/routine"), &c))
                .await
                .2
                .contains("Swim")
        );
        assert_eq!(
            send(&s, authed(post_form("/admin/routine/7/delete", ""), &c))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn study_cards_from_the_phone() {
        let s = state(true).await;
        let c = login(&s).await;
        let read = async |path: &str| send(&s, authed(get(path), &c)).await;
        let write = async |path: &str, form: &str| {
            let (status, headers, _) = send(&s, authed(post_form(path, form), &c)).await;
            let to = headers
                .get("location")
                .map(|l| l.to_str().unwrap().to_string());
            (status, to.unwrap_or_default())
        };

        // Behind the PIN like the rest of /admin.
        assert_eq!(
            send(&s, post_form("/admin/study", "name=Rust")).await.0,
            StatusCode::UNAUTHORIZED
        );

        // A new topic opens its own page, where cards are added.
        assert!(read("/admin/study").await.2.contains("No topics yet"));
        assert_eq!(
            write("/admin/study", "name=+Rust+").await.1,
            "/admin/study/1"
        );
        let card = "question=What+is+%3CT%3E%3F&answer=A+type%0D%0Aparameter&source=Book+10.1";
        assert_eq!(
            write("/admin/study/1/cards", card).await.1,
            "/admin/study/1"
        );
        let page = read("/admin/study/1").await.2;
        assert!(
            page.contains("1 card<") && page.contains("A type\nparameter"),
            "{page}"
        );
        assert!(!page.contains("<T>"), "card text is escaped");
        let due: bool = sqlx::query_scalar(
            "SELECT state = 0 AND last_review IS NULL AND due <= unixepoch() FROM cards",
        )
        .fetch_one(&s.pool)
        .await
        .unwrap();
        assert!(due, "a new card is due at once");
        assert!(read("/admin/study").await.2.contains("1 due now"));
        // It's on the TV, its answer still hidden.
        assert!(
            send(&s, get("/tv"))
                .await
                .2
                .contains("What is &#60;T&#62;?")
        );
        let tv = send(&s, get("/tv/panels")).await.2;
        assert!(
            tv.contains("Study · <span") && tv.contains(r#"" hidden>A type"#),
            "{tv}"
        );

        // Edit the card and the topic; editing keeps the card's schedule.
        sqlx::query("UPDATE cards SET state = 2, last_review = 5, due = 99")
            .execute(&s.pool)
            .await
            .unwrap();
        assert!(
            read("/admin/cards/1")
                .await
                .2
                .contains(r#"value="Book 10.1""#)
        );
        let (_, to) = write("/admin/cards/1", "question=Q2&answer=A2").await;
        assert_eq!(to, "/admin/study/1");
        let row: (String, String, i64, i64) =
            sqlx::query_as("SELECT question, source, state, due FROM cards")
                .fetch_one(&s.pool)
                .await
                .unwrap();
        assert_eq!(row, ("Q2".into(), "".into(), 2, 99));
        write("/admin/study/1", "name=Rust+book&color=%2300AAFF").await;
        let page = read("/admin/study").await.2;
        assert!(page.contains("Rust book") && page.contains("#00aaff") && page.contains("Paused"));

        // Bad input is refused; missing topics and cards are 404.
        let long = format!("question={}&answer=a", "x".repeat(501));
        for (path, form) in [
            ("/admin/study", "name=+"),
            ("/admin/study/1", "name=Rust&color=blue"),
            ("/admin/study/1/cards", "question=Q&answer=+"),
            ("/admin/study/1/cards", &long),
            ("/admin/cards/1", "question=&answer=a"),
        ] {
            assert_eq!(write(path, form).await.0, StatusCode::BAD_REQUEST, "{path}");
        }
        for path in ["/admin/study/9", "/admin/cards/9"] {
            assert_eq!(read(path).await.0, StatusCode::NOT_FOUND);
        }
        for (path, form) in [
            ("/admin/study/9", "name=x&color=%23000000"),
            ("/admin/study/9/cards", "question=q&answer=a"),
            ("/admin/study/9/delete", ""),
            ("/admin/cards/9", "question=q&answer=a"),
            ("/admin/cards/9/delete", ""),
        ] {
            assert_eq!(write(path, form).await.0, StatusCode::NOT_FOUND, "{path}");
        }

        // Deleting a card goes back to its topic; deleting a topic takes its
        // cards and their reviews along.
        write("/admin/study/1/cards", "question=Q3&answer=A3").await;
        assert_eq!(write("/admin/cards/1/delete", "").await.1, "/admin/study/1");
        sqlx::query(
            "INSERT INTO review_log (card_id, rating, reviewed_at) SELECT id, 3, 0 FROM cards",
        )
        .execute(&s.pool)
        .await
        .unwrap();
        assert_eq!(write("/admin/study/1/delete", "").await.1, "/admin/study");
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM cards) + (SELECT count(*) FROM review_log)",
        )
        .fetch_one(&s.pool)
        .await
        .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn rate_cards_from_the_phone() {
        let s = state(true).await;
        let c = login(&s).await;
        let read = async |path: &str| send(&s, authed(get(path), &c)).await.2;
        let write =
            async |path: &str, form: &str| send(&s, authed(post_form(path, form), &c)).await.0;
        assert!(read("/admin/review").await.contains("No cards due"));
        assert_eq!(send(&s, get("/tv/study")).await.2, "");
        assert_eq!(
            send(&s, post_form("/admin/review", "card=1&rating=3"))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );

        write("/admin/study", "name=Rust").await;
        for q in ["First", "Second"] {
            let card = format!("question={q}&answer=A");
            write("/admin/study/1/cards", &card).await;
        }
        // The phone and the TV show the same card.
        assert!(read("/admin/review").await.contains("First"));
        assert!(
            send(&s, get("/tv/panels"))
                .await
                .2
                .contains(r#"data-card="1""#)
        );

        // Rating it moves both on. A second tap changes nothing.
        for bad in ["card=1&rating=0", "card=1&rating=5"] {
            assert_eq!(write("/admin/review", bad).await, StatusCode::BAD_REQUEST);
        }
        for _ in 0..2 {
            let status = write("/admin/review", "card=1&rating=3").await;
            assert_eq!(status, StatusCode::SEE_OTHER);
        }
        assert_eq!(send(&s, get("/tv/study")).await.2, "2");
        assert!(read("/admin/review").await.contains("Second"));
        let logged: Vec<(i64, i64)> = sqlx::query_as("SELECT card_id, rating FROM review_log")
            .fetch_all(&s.pool)
            .await
            .unwrap();
        assert_eq!(logged, [(1, 3)]);
    }

    #[tokio::test]
    async fn cards_from_notes() {
        let s = state(true).await;
        let c = login(&s).await;
        let write = async |path: &str, form: &str| {
            let (status, _, body) = send(&s, authed(post_form(path, form), &c)).await;
            (status, body)
        };
        write("/admin/study", "name=Rust").await;

        // No AI key: the page says so, and keeps the notes.
        let page = send(&s, authed(get("/admin/study/1/drafts"), &c)).await.2;
        assert!(page.contains("AI is off"));
        let (status, page) = write("/admin/study/1/drafts", "notes=My+notes").await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("AI is off") && page.contains(">My notes</textarea>"));

        // Only the ticked drafts are saved, as edited, with the source.
        let save = "/admin/study/1/drafts/save";
        let form = "source=Book&keep=on&question=Q1&answer=A1&question=Q2&answer=A2\
                    &keep=on&question=Q3+edited&answer=A3";
        assert_eq!(write(save, form).await.0, StatusCode::SEE_OTHER);
        let cards: Vec<(String, String, String)> =
            sqlx::query_as("SELECT question, answer, source FROM cards ORDER BY id")
                .fetch_all(&s.pool)
                .await
                .unwrap();
        let card = |q: &str, a: &str| (q.to_string(), a.to_string(), "Book".to_string());
        assert_eq!(cards, [card("Q1", "A1"), card("Q3 edited", "A3")]);

        // Nothing ticked, or one bad card: nothing is saved.
        for bad in [
            "question=Q&answer=A",
            "keep=on&question=Q&answer=A&keep=on&question=&answer=A",
        ] {
            assert_eq!(write(save, bad).await.0, StatusCode::BAD_REQUEST);
        }
        for (path, form) in [
            ("/admin/study/9/drafts", "notes=x"),
            ("/admin/study/9/drafts/save", "keep=on&question=Q&answer=A"),
        ] {
            assert_eq!(write(path, form).await.0, StatusCode::NOT_FOUND);
        }
        assert_eq!(
            write("/admin/study/1/drafts", "notes=+").await.0,
            StatusCode::BAD_REQUEST
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM cards")
            .fetch_one(&s.pool)
            .await
            .unwrap();
        assert_eq!(count, 2);
    }

    #[tokio::test]
    async fn follow_ups_after_a_miss() {
        let s = state(true).await;
        let c = login(&s).await;
        let read = async |path: &str| send(&s, authed(get(path), &c)).await.2;
        let write = async |path: &str, form: &str| {
            let (_, headers, body) = send(&s, authed(post_form(path, form), &c)).await;
            let to = headers
                .get("location")
                .map(|l| l.to_str().unwrap().to_string());
            (to.unwrap_or_default(), body)
        };
        write("/admin/study", "name=Rust").await;
        write("/admin/study/1/cards", "question=Why+Rc&answer=Many+owners").await;

        // Again offers an explanation; the other ratings don't.
        let (to, _) = write("/admin/review", "card=1&rating=1").await;
        assert_eq!(to, "/admin/review?missed=1");
        assert!(read(&to).await.contains("/admin/cards/1/followups"));
        assert!(!read("/admin/review").await.contains("followups"));

        // No AI key: it says so, and the miss stays.
        let (_, page) = write("/admin/cards/1/followups", "").await;
        assert!(page.contains("AI is off") && page.contains("Why Rc"));

        // Follow-ups join the topic, linked to the missed card, then back to
        // reviewing. A card of another topic can't be the origin.
        let save = "followup_of=1&source=&keep=on&question=Rc+or+Box&answer=A";
        let (to, _) = write("/admin/study/1/drafts/save", save).await;
        assert_eq!(to, "/admin/review");
        write("/admin/study", "name=Piano").await;
        write("/admin/study/2/drafts/save", save).await;
        let from: Vec<Option<i64>> =
            sqlx::query_scalar("SELECT followup_of FROM cards ORDER BY id")
                .fetch_all(&s.pool)
                .await
                .unwrap();
        assert_eq!(from, [None, Some(1), None]);

        // The day's review lists the miss and its follow-up.
        let today = chrono::Local::now().date_naive();
        write(&format!("/admin/history/{today}/review"), "").await;
        let page = read(&format!("/admin/history/{today}")).await;
        assert!(
            page.contains("1 card missed") && page.contains("+ Rc or Box"),
            "{page}"
        );

        // Deleting the missed card keeps its follow-up.
        write("/admin/cards/1/delete", "").await;
        assert!(read("/admin/study/1").await.contains("Rc or Box"));
    }

    #[tokio::test]
    async fn weak_topics_are_suggested() {
        let s = state(true).await;
        let c = login(&s).await;
        let read = async |path: &str| send(&s, authed(get(path), &c)).await.2;
        let write =
            async |path: &str, form: &str| send(&s, authed(post_form(path, form), &c)).await.0;
        write("/admin/study", "name=Rust").await;
        for i in 1..=4 {
            write("/admin/study/1/cards", &format!("question=Q{i}&answer=A")).await;
        }
        assert!(read("/admin/study").await.contains("Learning"));
        for i in 1..=3 {
            write("/admin/review", &format!("card={i}&rating=1")).await;
        }
        // On the phone, on the TV next to its card, and in the day's review.
        assert!(
            read("/admin/study")
                .await
                .contains("0% right in two weeks · 3 missed this week")
        );
        assert!(
            send(&s, get("/tv/panels"))
                .await
                .2
                .contains(r#"<span class="tag delayed">Weak</span>"#)
        );
        let today = chrono::Local::now().date_naive();
        write(&format!("/admin/history/{today}/review"), "").await;
        assert!(
            read(&format!("/admin/history/{today}"))
                .await
                .contains("Weak topics")
        );

        // A suggested session, rejected and then accepted.
        let day = today + chrono::Days::new(1);
        let url = format!("/admin/plan/day?date={day}");
        let form = format!("date={day}&time=18:00&duration=30");
        for (action, task) in [("reject", false), ("time", true)] {
            let start = calendar::local_to_utc(day.and_hms_opt(17, 0, 0).unwrap());
            sqlx::query("INSERT INTO study_drafts VALUES (1, ?, ?, 30, 'Re-read Q1')")
                .bind(day.to_string())
                .bind(start.timestamp())
                .execute(&s.pool)
                .await
                .unwrap();
            let page = read(&url).await;
            assert!(page.contains("Weak topic · 0% right lately"), "{page}");
            assert!(page.contains(r#"id="draft--1""#) && page.contains("17:00–17:30"));
            let path = format!("/admin/plan/topics/1/{action}");
            assert_eq!(write(&path, &form).await, StatusCode::SEE_OTHER);
            let page = read(&url).await;
            assert!(!page.contains("Suggested times"));
            assert_eq!(page.contains("18:00–18:30"), task);
        }
    }

    #[tokio::test]
    async fn plan_tomorrow_from_the_phone() {
        let s = state(true).await;
        let c = login(&s).await;
        let today = chrono::Local::now().date_naive();
        let tomorrow = today + chrono::Days::new(1);
        let day = |d: chrono::NaiveDate| format!("/admin/plan/day?date={d}");

        assert_eq!(
            send(&s, get("/admin/plan/day")).await.0,
            StatusCode::SEE_OTHER
        );
        assert_eq!(
            send(&s, post_form("/admin/plan/day/tasks", "title=x"))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );

        // Today by default, linked from Departures.
        assert!(
            send(&s, authed(get("/admin"), &c))
                .await
                .2
                .contains(r#"href="/admin/plan/day""#)
        );
        let (status, _, page) = send(&s, authed(get("/admin/plan/day"), &c)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(page.contains("<small>Today</small>") && page.contains("tl-now"));

        // Tomorrow: a block from the routine, a task added with a time, one
        // without.
        let code = routine::day_code(tomorrow.weekday());
        let block =
            format!("name=Piano&color=%2300aaff&{code}=on&start_time=19:00&duration=45&active=on");
        send(&s, authed(post_form("/admin/routine", &block), &c)).await;
        let (status, headers, _) = send(
            &s,
            authed(
                post_form(
                    "/admin/plan/day/tasks",
                    &format!("date={tomorrow}&title=Dentist&time=09:30&duration=60"),
                ),
                &c,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], day(tomorrow).as_str());
        send(
            &s,
            authed(
                post_form(
                    "/admin/plan/day/tasks",
                    &format!("date={tomorrow}&title=Write+README"),
                ),
                &c,
            ),
        )
        .await;
        let page = send(&s, authed(get(&day(tomorrow)), &c)).await.2;
        assert!(page.contains("<small>Tomorrow</small>") && !page.contains("tl-now"));
        assert!(
            page.contains("Piano") && page.contains("19:00–19:45"),
            "{page}"
        );
        assert!(page.contains("Dentist") && page.contains("09:30–10:30"));
        let (tl, list) = page.split_once("No time yet").unwrap();
        assert!(tl.contains("Dentist") && !tl.contains("Write README"));
        assert!(list.contains("Write README") && !list.contains("Dentist"));

        // Tap the unscheduled one, give it a time: it joins the timeline.
        let page = send(&s, authed(get(&format!("{}&task=2", day(tomorrow))), &c))
            .await
            .2;
        assert!(page.contains(r#"action="/admin/plan/tasks/2/time""#));
        assert!(!page.contains(r#"name="clear""#), "no time to clear yet");
        let set = format!("date={tomorrow}&time=14:00&duration=90");
        let (status, headers, _) =
            send(&s, authed(post_form("/admin/plan/tasks/2/time", &set), &c)).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], day(tomorrow).as_str());
        let page = send(&s, authed(get(&day(tomorrow)), &c)).await.2;
        assert!(
            page.contains("14:00–15:30") && page.contains("Every task on this day has a time.")
        );

        // "No time" takes it off the timeline but keeps it on the day.
        let clear = format!("date={tomorrow}&time=14:00&duration=90&clear=1");
        send(
            &s,
            authed(post_form("/admin/plan/tasks/2/time", &clear), &c),
        )
        .await;
        let page = send(&s, authed(get(&day(tomorrow)), &c)).await.2;
        assert!(
            page.split_once("No time yet")
                .unwrap()
                .1
                .contains("Write README")
        );

        // Bad input is refused; missing tasks and bad dates are 404.
        for body in [
            format!("date={tomorrow}&time=25:00"),
            format!("date={tomorrow}&duration=0"),
            "date=nope&time=10:00".to_string(),
        ] {
            assert_eq!(
                send(&s, authed(post_form("/admin/plan/tasks/2/time", &body), &c))
                    .await
                    .0,
                StatusCode::BAD_REQUEST,
                "{body}"
            );
        }
        assert_eq!(
            send(
                &s,
                authed(
                    post_form("/admin/plan/day/tasks", &format!("date={tomorrow}&title=+")),
                    &c
                )
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            send(
                &s,
                authed(
                    post_form("/admin/plan/tasks/99/time", &format!("date={tomorrow}")),
                    &c
                )
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&s, authed(get("/admin/plan/day?date=2026-02-30"), &c))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn accept_or_reject_suggestions() {
        let s = state(true).await;
        let c = login(&s).await;
        let today = chrono::Local::now().date_naive();
        let tomorrow = today + chrono::Days::new(1);
        let url = format!("/admin/plan/day?date={tomorrow}");
        let form = format!("date={tomorrow}");
        let send_form =
            async |path: &str, body: &str| send(&s, authed(post_form(path, body), &c)).await;
        assert_eq!(
            send(&s, post_form("/admin/plan/day/suggest", &form))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );

        // No API key: the day view says so.
        let (status, _, page) = send_form("/admin/plan/day/suggest", &form).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(page.contains("Set AI_API_KEY") && page.contains("Plan my day"));

        // Past days can't be planned.
        let yesterday = today - chrono::Days::new(1);
        let past = format!("date={yesterday}");
        assert_eq!(
            send_form("/admin/plan/day/suggest", &past).await.0,
            StatusCode::BAD_REQUEST
        );
        let page = send(
            &s,
            authed(get(&format!("/admin/plan/day?date={yesterday}")), &c),
        )
        .await
        .2;
        assert!(!page.contains("Plan my day"));

        // Two suggestions, as the planner stores them.
        for (id, title, hour) in [(1, "Essay", 10), (2, "Taxes", 11)] {
            let add = format!("{form}&title={title}");
            send_form("/admin/plan/day/tasks", &add).await;
            let start = calendar::local_to_utc(tomorrow.and_hms_opt(hour, 0, 0).unwrap());
            sqlx::query("INSERT INTO plan_drafts VALUES (?, ?, ?, 45, 'Quiet <hour>')")
                .bind(id)
                .bind(tomorrow.to_string())
                .bind(start.timestamp())
                .execute(&s.pool)
                .await
                .unwrap();
        }
        let page = send(&s, authed(get(&url), &c)).await.2;
        assert!(page.contains(r#"id="draft-1""#) && page.contains(r##"href="#draft-2""##));
        assert!(page.contains("10:00–10:45") && !page.contains("<hour>"));
        let start = async |id| {
            tasks::get(&s.pool, id)
                .await
                .unwrap()
                .unwrap()
                .scheduled_start
        };
        assert_eq!(start(1).await, None, "a draft sets nothing");

        // Accept one with an edited time, reject the other.
        let accept = format!("{form}&time=12:30&duration=60");
        let (status, headers, _) = send_form("/admin/plan/tasks/1/time", &accept).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], url.as_str());
        let reject = format!("{form}&time=11:00&duration=45");
        let (status, _, _) = send_form("/admin/plan/tasks/2/reject", &reject).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(start(1).await.is_some() && start(2).await.is_none());
        let page = send(&s, authed(get(&url), &c)).await.2;
        assert!(page.contains("12:30–13:30") && !page.contains("Suggested times"));

        // Taking the time off later doesn't bring the suggestion back.
        send_form("/admin/plan/tasks/1/time", &format!("{form}&clear=1")).await;
        let page = send(&s, authed(get(&url), &c)).await.2;
        assert!(!page.contains("Suggested times"));
    }

    #[tokio::test]
    async fn accept_or_reject_days_and_weeks() {
        let s = state(true).await;
        let c = login(&s).await;
        let today = chrono::Local::now().date_naive();
        let monday = tasks::week_start(today) + chrono::Days::new(7);
        let wednesday = monday + chrono::Days::new(2);
        let first = chrono::Datelike::with_day(&monday, 1).unwrap();
        let week = format!("/admin/plan/week?date={monday}");
        let month = format!("/admin/plan/month?date={first}");
        let send_form =
            async |path: &str, body: &str| send(&s, authed(post_form(path, body), &c)).await;

        for (what, date) in [("week", monday), ("month", first)] {
            let path = format!("/admin/plan/{what}/suggest");
            let form = format!("date={date}");
            assert_eq!(
                send(&s, post_form(&path, &form)).await.0,
                StatusCode::UNAUTHORIZED
            );
            let (status, _, page) = send_form(&path, &form).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert!(page.contains("Set AI_API_KEY"));
            assert!(page.contains(&format!("Plan my {what}")));
            assert_eq!(
                send_form(&path, "date=2020-01-01").await.0,
                StatusCode::BAD_REQUEST
            );
            let old = format!("/admin/plan/{what}?date=2020-01-01");
            let page = send(&s, authed(get(&old), &c)).await.2;
            assert!(!page.contains("Plan my"));
        }

        // Two tasks of next week with a day, a goal with a week.
        for (title, horizon, date, to, slot) in [
            ("Essay", "week", monday, "today", wednesday),
            ("Taxes", "week", monday, "today", wednesday),
            ("Trip", "month", first, "week", monday),
        ] {
            let id = tasks::create(&s.pool, title, horizon, date, 0)
                .await
                .unwrap();
            sqlx::query("INSERT INTO move_drafts VALUES (?, ?, ?, 'Free <day>')")
                .bind(id)
                .bind(to)
                .bind(slot.to_string())
                .execute(&s.pool)
                .await
                .unwrap();
        }
        let page = send(&s, authed(get(&week), &c)).await.2;
        assert!(page.contains("Suggested days") && page.contains("Plan again"));
        assert!(page.contains(r#"id="draft-1""#) && page.contains(r##"href="#draft-2""##));
        assert!(page.contains(&format!(r#"<option value="day:{wednesday}" selected>"#)));
        assert!(!page.contains("<day>") && !page.contains("Trip"));
        let page = send(&s, authed(get(&month), &c)).await.2;
        assert!(page.contains("Suggested weeks") && page.contains(r#"id="draft-3""#));
        assert!(page.contains(&format!(r#"<option value="week:{monday}" selected>"#)));
        assert!(!page.contains(r#"id="draft-1""#));

        let at = async |id| {
            let t = tasks::get(&s.pool, id).await.unwrap().unwrap();
            (t.horizon, t.horizon_date.unwrap())
        };
        assert_eq!(
            at(1).await,
            ("week".into(), monday.to_string()),
            "a draft moves nothing"
        );

        // Accept one on another day, reject the other; back to the week.
        let accept = format!("to=day:{monday}&back={week}");
        let (status, headers, _) = send_form("/admin/plan/tasks/1/move", &accept).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], week.as_str());
        let reject = format!("to=day:{wednesday}&back={week}");
        let (_, headers, _) = send_form("/admin/plan/tasks/2/reject", &reject).await;
        assert_eq!(headers["location"], week.as_str());
        assert_eq!(at(1).await, ("today".into(), monday.to_string()));
        assert_eq!(at(2).await, ("week".into(), monday.to_string()));
        let page = send(&s, authed(get(&week), &c)).await.2;
        assert!(!page.contains("Suggested days") && page.contains("Taxes"));

        let accept = format!("to=week:{monday}&back={month}");
        send_form("/admin/plan/tasks/3/move", &accept).await;
        assert_eq!(at(3).await, ("week".into(), monday.to_string()));
        let drafts: i64 = sqlx::query_scalar("SELECT count(*) FROM move_drafts")
            .fetch_one(&s.pool)
            .await
            .unwrap();
        assert_eq!(drafts, 0);
    }

    #[tokio::test]
    async fn week_and_month_plans() {
        let s = state(true).await;
        let c = login(&s).await;
        send(
            &s,
            authed(
                post_form("/admin/tasks", "title=Write+README&horizon=week"),
                &c,
            ),
        )
        .await;
        send(
            &s,
            authed(
                post_form("/admin/tasks", "title=Plan+trip&horizon=month"),
                &c,
            ),
        )
        .await;

        let (status, _, week) = send(&s, authed(get("/admin/plan/week"), &c)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(week.contains("This week, no day yet") && week.contains("Write README"));
        assert!(
            week.contains(r#"action="/admin/plan/tasks/1/move""#),
            "move menu on the unplaced task"
        );

        // Move it onto today: it leaves the unplaced list and shows on its day.
        let today = chrono::Local::now()
            .date_naive()
            .format("%Y-%m-%d")
            .to_string();
        let form = format!("to=day:{today}&back=/admin/plan/week");
        let (status, headers, _) =
            send(&s, authed(post_form("/admin/plan/tasks/1/move", &form), &c)).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], "/admin/plan/week");
        let t = tasks::get(&s.pool, 1).await.unwrap().unwrap();
        assert_eq!(
            (t.horizon.as_str(), t.horizon_date.as_deref()),
            ("today", Some(today.as_str()))
        );
        let (_, _, week) = send(&s, authed(get("/admin/plan/week"), &c)).await;
        assert!(week.contains("Nothing waiting for a day."));

        let (status, _, month) = send(&s, authed(get("/admin/plan/month"), &c)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(month.contains("This month, no week yet") && month.contains("Plan trip"));
        assert!(
            month.contains("1 on days"),
            "README now counts in this week's row"
        );

        // Bad input and foreign redirects.
        assert_eq!(
            send(
                &s,
                authed(
                    post_form("/admin/plan/tasks/2/move", "to=year:2026-01-01"),
                    &c
                )
            )
            .await
            .0,
            StatusCode::BAD_REQUEST
        );
        let (_, headers, _) = send(
            &s,
            authed(
                post_form(
                    "/admin/plan/tasks/2/move",
                    &format!("to=week:{today}&back=https://evil.example"),
                ),
                &c,
            ),
        )
        .await;
        assert_eq!(
            headers["location"], "/admin/plan/week",
            "back only to plan pages"
        );
        assert_eq!(
            send(
                &s,
                authed(post_form("/admin/plan/tasks/99/move", &form), &c)
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&s, authed(get("/admin/plan/week?date=soon"), &c))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            send(&s, post_form("/admin/plan/tasks/2/move", &form))
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn manifest_and_icon_are_public() {
        let s = state(true).await;
        let (status, headers, body) = send(&s, get("/manifest.webmanifest")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "application/manifest+json");
        assert!(body.contains(r#""start_url": "/admin""#));
        let (status, headers, _) = send(&s, get("/static/icon.svg")).await;
        assert_eq!(
            (status, headers["content-type"].to_str().unwrap()),
            (StatusCode::OK, "image/svg+xml")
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
