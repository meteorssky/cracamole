use crate::limit::Limiter;
use axum::http::{header, HeaderMap, StatusCode};
use cracamole_store::credentials::{Credentials, VerifyError};
use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

pub const COOKIE: &str = "cracamole_session";
pub const SESSION_TTL: Duration = Duration::from_secs(8 * 60 * 60);

pub struct Session {
    pub expires: Instant,
    pub cancel: CancellationToken,
}
pub struct Auth {
    credentials: Credentials,
    sessions: Mutex<HashMap<String, Session>>,
    limiter: Mutex<Limiter>,
    pub secure_cookie: bool,
}

impl Auth {
    pub async fn new(
        username: String,
        password: String,
        secure_cookie: bool,
    ) -> Result<Self, String> {
        let credentials = Credentials::new(username, password).await?;
        Ok(Self {
            credentials,
            sessions: Mutex::new(HashMap::new()),
            limiter: Mutex::new(Limiter::default()),
            secure_cookie,
        })
    }

    pub async fn login(
        &self,
        ip: IpAddr,
        username: String,
        password: String,
    ) -> Result<String, StatusCode> {
        let mut password = Zeroizing::new(password);
        // 先預扣再驗證，並行請求才無法超過額度。鎖只在這個區塊內持有。
        let (reservation, delay) = {
            let mut limiter = self.limiter.lock().await;
            let now = clock();
            let Some(reservation) = limiter.reserve(ip, now) else {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            };
            (reservation, limiter.delay(now))
        };
        // 延遲期間不持有鎖，也尚未取得 Argon2 併發額度。
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let verified = self
            .credentials
            .verify(&username, std::mem::take(&mut *password))
            .await;
        {
            let mut limiter = self.limiter.lock().await;
            match verified {
                Ok(true) => limiter.succeed(reservation),
                Ok(false) => {
                    limiter.fail(clock());
                    return Err(StatusCode::UNAUTHORIZED);
                }
                Err(error) => {
                    limiter.refund(reservation);
                    return Err(match error {
                        VerifyError::Busy => StatusCode::TOO_MANY_REQUESTS,
                        VerifyError::Internal => StatusCode::INTERNAL_SERVER_ERROR,
                    });
                }
            }
        }
        let now = Instant::now();
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, session| {
            let keep = session.expires > now;
            if !keep {
                session.cancel.cancel();
            }
            keep
        });
        if sessions.len() >= 128 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        sessions.insert(
            token.clone(),
            Session {
                expires: Instant::now() + SESSION_TTL,
                cancel: CancellationToken::new(),
            },
        );
        Ok(token)
    }

    pub async fn authorize(
        &self,
        headers: &HeaderMap,
    ) -> Result<(Instant, CancellationToken), StatusCode> {
        let token = token(headers).ok_or(StatusCode::UNAUTHORIZED)?;
        let mut sessions = self.sessions.lock().await;
        match sessions.get(token) {
            Some(session) if session.expires > Instant::now() => {
                Ok((session.expires, session.cancel.clone()))
            }
            _ => {
                if let Some(session) = sessions.remove(token) {
                    session.cancel.cancel();
                }
                Err(StatusCode::UNAUTHORIZED)
            }
        }
    }

    /// Whether there was a login to end.
    pub async fn logout(&self, headers: &HeaderMap) -> bool {
        let Some(token) = token(headers) else {
            return false;
        };
        let session = self.sessions.lock().await.remove(token);
        session.inspect(|session| session.cancel.cancel()).is_some()
    }
    /// `Origin` 必須與 `Host` 一致；啟用 Secure cookie 時只接受 `https`。
    pub fn same_origin(&self, headers: &HeaderMap) -> Result<(), StatusCode> {
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .ok_or(StatusCode::FORBIDDEN)?;
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|h| h.to_str().ok())
            .ok_or(StatusCode::FORBIDDEN)?;
        let uri = origin
            .parse::<axum::http::Uri>()
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let scheme_allowed = match uri.scheme_str() {
            Some("https") => true,
            Some("http") => !self.secure_cookie,
            _ => false,
        };
        if !scheme_allowed
            || uri
                .authority()
                .is_none_or(|a| !a.as_str().eq_ignore_ascii_case(host))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
    pub fn cookie(&self, token: &str) -> String {
        format!(
            "{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
            SESSION_TTL.as_secs(),
            if self.secure_cookie { "; Secure" } else { "" }
        )
    }
}

/// 限流用的時鐘；測試暫停 tokio 時鐘即可控制。
fn clock() -> std::time::Instant {
    tokio::time::Instant::now().into_std()
}

fn token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::COOKIE)?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|pair| {
            let (name, value) = pair.trim().split_once('=')?;
            (name == COOKIE).then_some(value)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn web_expired_session_revokes_the_cookie_and_active_tunnel() {
        let auth = Auth::new("admin".into(), "a-long-admin-password".into(), true)
            .await
            .unwrap();
        let token = auth
            .login(
                "127.0.0.1".parse().unwrap(),
                "admin".into(),
                "a-long-admin-password".into(),
            )
            .await
            .unwrap();
        assert!(auth.cookie(&token).ends_with("; Secure"));
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, format!("{COOKIE}={token}").parse().unwrap());
        let (_, cancel) = auth.authorize(&headers).await.unwrap();
        auth.sessions.lock().await.get_mut(&token).unwrap().expires =
            Instant::now() - Duration::from_secs(1);
        assert_eq!(
            auth.authorize(&headers).await.unwrap_err(),
            StatusCode::UNAUTHORIZED
        );
        assert!(cancel.is_cancelled());
    }

    const ADMIN_PASSWORD: &str = "a-long-admin-password";

    async fn auth(secure_cookie: bool) -> Auth {
        Auth::new("admin".into(), ADMIN_PASSWORD.into(), secure_cookie)
            .await
            .unwrap()
    }
    async fn attempt(auth: &Auth, ip: &str, password: &str) -> Result<(), StatusCode> {
        auth.login(ip.parse().unwrap(), "admin".into(), password.into())
            .await
            .map(|_| ())
    }
    /// 依序失敗 `count` 次，全部必須是「密碼錯誤」而非被限流。
    async fn fail(auth: &Auth, ip: &str, count: usize) {
        for _ in 0..count {
            assert_eq!(
                attempt(auth, ip, "wrong").await,
                Err(StatusCode::UNAUTHORIZED)
            );
        }
    }

    #[tokio::test]
    async fn web_login_counts_failures_only_and_success_resets_the_count() {
        let auth = auth(false).await;
        for _ in 0..11 {
            attempt(&auth, "192.0.2.1", ADMIN_PASSWORD).await.unwrap();
        }
        fail(&auth, "192.0.2.1", 9).await;
        attempt(&auth, "192.0.2.1", ADMIN_PASSWORD).await.unwrap();
        fail(&auth, "192.0.2.1", 10).await;
        assert_eq!(
            attempt(&auth, "192.0.2.1", ADMIN_PASSWORD).await,
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
    }

    #[tokio::test]
    async fn web_login_reserves_before_verifying_and_refunds_when_busy() {
        let auth = auth(false).await;
        fail(&auth, "192.0.2.1", 9).await;
        // 剩一次額度時，並行的第二、三個請求在驗證前就被拒絕。
        let (first, second, third) = tokio::join!(
            attempt(&auth, "192.0.2.1", "wrong"),
            attempt(&auth, "192.0.2.1", ADMIN_PASSWORD),
            attempt(&auth, "192.0.2.1", ADMIN_PASSWORD),
        );
        assert_eq!(first, Err(StatusCode::UNAUTHORIZED));
        assert_eq!(second, Err(StatusCode::TOO_MANY_REQUESTS));
        assert_eq!(third, Err(StatusCode::TOO_MANY_REQUESTS));

        // Argon2 併發額度只有兩個：第三個回忙碌，退還預扣。
        let (first, second, busy) = tokio::join!(
            attempt(&auth, "192.0.2.2", "wrong"),
            attempt(&auth, "192.0.2.2", "wrong"),
            attempt(&auth, "192.0.2.2", "wrong"),
        );
        assert_eq!(first, Err(StatusCode::UNAUTHORIZED));
        assert_eq!(second, Err(StatusCode::UNAUTHORIZED));
        assert_eq!(busy, Err(StatusCode::TOO_MANY_REQUESTS));
        fail(&auth, "192.0.2.2", 8).await;
        assert_eq!(
            attempt(&auth, "192.0.2.2", "wrong").await,
            Err(StatusCode::TOO_MANY_REQUESTS)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn web_global_failures_delay_without_holding_the_lock_or_hash_permits() {
        let auth = std::sync::Arc::new(auth(false).await);
        for _ in 0..60 {
            auth.limiter.lock().await.fail(clock());
        }
        let start = tokio::time::Instant::now();
        let waiting = tokio::spawn({
            let auth = auth.clone();
            async move { attempt(&auth, "192.0.2.1", ADMIN_PASSWORD).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        assert!(auth.limiter.try_lock().is_ok());
        // 兩個雜湊額度都還可用。
        let (first, second) = tokio::join!(
            auth.credentials.verify("admin", "wrong".into()),
            auth.credentials.verify("admin", "wrong".into()),
        );
        assert!(first.is_ok() && second.is_ok());
        // 只拖慢，不拒絕。
        waiting.await.unwrap().unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(2));

        tokio::time::advance(Duration::from_secs(60)).await;
        let recovered = tokio::time::Instant::now();
        attempt(&auth, "192.0.2.1", ADMIN_PASSWORD).await.unwrap();
        assert_eq!(recovered.elapsed(), Duration::ZERO);
    }

    #[tokio::test]
    async fn secure_cookie_accepts_only_https_origins() {
        let headers = |origin: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, "nas.example".parse().unwrap());
            headers.insert(header::ORIGIN, origin.parse().unwrap());
            headers
        };
        let plain = auth(false).await;
        let secure = auth(true).await;
        for origin in ["http://nas.example", "https://NAS.example"] {
            assert!(plain.same_origin(&headers(origin)).is_ok(), "{origin}");
        }
        assert!(secure.same_origin(&headers("https://nas.example")).is_ok());
        assert_eq!(
            secure.same_origin(&headers("http://nas.example")),
            Err(StatusCode::FORBIDDEN)
        );
        for origin in ["ws://nas.example", "null", "https://other.example"] {
            assert!(plain.same_origin(&headers(origin)).is_err(), "{origin}");
            assert!(secure.same_origin(&headers(origin)).is_err(), "{origin}");
        }
    }

    #[tokio::test]
    async fn web_bootstrap_has_no_default_or_short_admin_password() {
        assert!(Auth::new("admin".into(), "".into(), false).await.is_err());
        assert!(Auth::new("admin".into(), "short".into(), false)
            .await
            .is_err());
        assert!(Auth::new("admin".into(), "四個字元".into(), false)
            .await
            .is_err());
    }
}
