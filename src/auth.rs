//! Admin PIN (#22): one PIN from the environment, a signed session cookie,
//! and a limit on wrong tries. The TV pages never need it.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

use askama::Template;
use axum::{
    Form,
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Redirect, Response},
};
use hmac::{Hmac, KeyInit, Mac};
use serde::Deserialize;
use sha2::Sha256;

use crate::{AppState, page};

pub const COOKIE: &str = "calendar_session";
const SESSION_DAYS: i64 = 30;
const MAX_FAILURES: usize = 5;
const FAILURE_WINDOW: Duration = Duration::from_secs(15 * 60);

type HmacSha256 = Hmac<Sha256>;

pub struct Admin {
    pin: String,
    secret: Vec<u8>,
    /// When the recent wrong PINs happened.
    // ponytail: one global limit (single user, LAN/Tailscale only). Someone
    // guessing can lock me out for 15 min; per-IP limits if that ever matters.
    failures: Mutex<Vec<Instant>>,
}

pub enum Login {
    Ok(String),
    Wrong,
    TooMany(Duration),
}

impl Admin {
    /// Both values come from the environment. A short secret makes cookies
    /// guessable, so refuse to start rather than run with one.
    pub fn new(pin: &str, secret: &str) -> Result<Self, String> {
        if pin.trim().len() < 4 {
            return Err("ADMIN_PIN must be at least 4 characters".into());
        }
        if secret.len() < 32 {
            return Err(
                "SESSION_SECRET must be at least 32 characters (e.g. `openssl rand -hex 32`)"
                    .into(),
            );
        }
        Ok(Self {
            pin: pin.trim().to_string(),
            secret: secret.as_bytes().to_vec(),
            failures: Mutex::new(Vec::new()),
        })
    }

    fn mac(&self, data: &[u8]) -> HmacSha256 {
        let mut mac = HmacSha256::new_from_slice(&self.secret).expect("HMAC takes any key size");
        mac.update(data);
        mac
    }

    /// Checks a PIN; on success returns the cookie value to set.
    pub fn login(&self, pin: &str, now: Instant, unix_now: i64) -> Login {
        let mut failures = self.failures.lock().expect("not poisoned");
        failures.retain(|t| now.duration_since(*t) < FAILURE_WINDOW);
        if failures.len() >= MAX_FAILURES {
            return Login::TooMany(FAILURE_WINDOW - now.duration_since(failures[0]));
        }
        // Constant-time: compare MACs of both PINs, never the strings themselves.
        let expected = self.mac(self.pin.as_bytes()).finalize().into_bytes();
        if self
            .mac(pin.trim().as_bytes())
            .verify_slice(&expected)
            .is_ok()
        {
            failures.clear();
            Login::Ok(self.session(unix_now + SESSION_DAYS * 86_400))
        } else {
            failures.push(now);
            Login::Wrong
        }
    }

    /// "<expiry>.<hex hmac of expiry>"
    fn session(&self, expires: i64) -> String {
        let tag = self
            .mac(expires.to_string().as_bytes())
            .finalize()
            .into_bytes();
        format!("{expires}.{}", hex::encode(tag))
    }

    pub fn is_valid(&self, cookie: &str, unix_now: i64) -> bool {
        let Some((expires, tag)) = cookie.split_once('.') else {
            return false;
        };
        let (Ok(exp), Ok(tag)) = (expires.parse::<i64>(), hex::decode(tag)) else {
            return false;
        };
        exp > unix_now && self.mac(expires.as_bytes()).verify_slice(&tag).is_ok()
    }
}

/// Our session cookie's value, if the browser sent one.
pub fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

/// `Set-Cookie` for a session. HttpOnly (no JS access) and SameSite=Strict
/// (other sites can't post with it). Not `Secure`: the app is plain HTTP on
/// the LAN / Tailscale, which encrypts the traffic itself.
pub fn set_cookie(value: &str) -> String {
    format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        SESSION_DAYS * 86_400
    )
}

pub fn clear_cookie() -> String {
    format!("{COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")
}

/// Guard for /admin and every route that changes data. Pages without a valid
/// session go to the login form; writes get 401.
pub async fn require_admin(State(s): State<AppState>, req: Request, next: Next) -> Response {
    let Some(admin) = &s.admin else {
        return (StatusCode::SERVICE_UNAVAILABLE, ADMIN_OFF).into_response();
    };
    let now = chrono::Utc::now().timestamp();
    if session_cookie(req.headers()).is_some_and(|c| admin.is_valid(c, now)) {
        return next.run(req).await;
    }
    if req.method() == Method::GET {
        Redirect::to("/login").into_response()
    } else {
        (StatusCode::UNAUTHORIZED, "Log in first").into_response()
    }
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    error: Option<String>,
}

#[derive(Deserialize)]
pub struct LoginForm {
    pin: String,
}

const ADMIN_OFF: &str = "Admin is off: set ADMIN_PIN and SESSION_SECRET";

pub async fn login_form(State(s): State<AppState>) -> Response {
    if s.admin.is_none() {
        return (StatusCode::SERVICE_UNAVAILABLE, ADMIN_OFF).into_response();
    }
    page(LoginPage { error: None }).await
}

pub async fn login_submit(State(s): State<AppState>, Form(form): Form<LoginForm>) -> Response {
    let Some(admin) = &s.admin else {
        return (StatusCode::SERVICE_UNAVAILABLE, ADMIN_OFF).into_response();
    };
    let (status, error) =
        match admin.login(&form.pin, Instant::now(), chrono::Utc::now().timestamp()) {
            Login::Ok(cookie) => {
                return (
                    [(header::SET_COOKIE, set_cookie(&cookie))],
                    Redirect::to("/admin"),
                )
                    .into_response();
            }
            Login::Wrong => (StatusCode::UNAUTHORIZED, "Wrong PIN".to_string()),
            Login::TooMany(wait) => (
                StatusCode::TOO_MANY_REQUESTS,
                format!(
                    "Too many wrong tries. Try again in {} min.",
                    wait.as_secs().div_ceil(60)
                ),
            ),
        };
    let mut res = page(LoginPage { error: Some(error) }).await;
    *res.status_mut() = status;
    res
}

pub async fn logout() -> Response {
    (
        [(header::SET_COOKIE, clear_cookie())],
        Redirect::to("/login"),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn admin() -> Admin {
        Admin::new("2468", SECRET).unwrap()
    }

    #[test]
    fn rejects_weak_config() {
        assert!(Admin::new("12", SECRET).is_err());
        assert!(Admin::new("2468", "short").is_err());
    }

    #[test]
    fn session_cookies_are_signed_and_expire() {
        let a = admin();
        let Login::Ok(cookie) = a.login("2468", Instant::now(), 1_000) else {
            panic!("right PIN")
        };
        assert!(a.is_valid(&cookie, 1_000));
        assert!(
            !a.is_valid(&cookie, 1_000 + SESSION_DAYS * 86_400),
            "expired"
        );

        // Pushing the expiry forward breaks the signature.
        let (_, tag) = cookie.split_once('.').unwrap();
        assert!(!a.is_valid(&format!("9999999999.{tag}"), 1_000));
        // Another secret doesn't accept it; garbage is rejected.
        let other = Admin::new("2468", &SECRET.replace('0', "x")).unwrap();
        assert!(!other.is_valid(&cookie, 1_000));
        for junk in ["", ".", "abc", "123.zz", "123."] {
            assert!(!a.is_valid(junk, 0), "{junk:?}");
        }
    }

    #[test]
    fn wrong_pins_are_limited() {
        let a = admin();
        let t0 = Instant::now();
        for _ in 0..MAX_FAILURES {
            assert!(matches!(a.login("0000", t0, 0), Login::Wrong));
        }
        // Locked: even the right PIN is refused until the window passes.
        assert!(matches!(a.login("2468", t0, 0), Login::TooMany(_)));
        assert!(matches!(
            a.login("2468", t0 + FAILURE_WINDOW, 0),
            Login::Ok(_)
        ));
    }

    #[test]
    fn finds_the_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            "a=1; calendar_session=42.ab; b=2".parse().unwrap(),
        );
        assert_eq!(session_cookie(&h), Some("42.ab"));
        h.insert(header::COOKIE, "calendar_session_x=1".parse().unwrap());
        assert_eq!(session_cookie(&h), None);
    }
}
