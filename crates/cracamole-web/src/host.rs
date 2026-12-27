//! Host 檢查（防 DNS rebinding）：只接受 `localhost`、IP 位址字面值與明確允許的主機名稱。
//!
//! DNS rebinding 必須透過攻擊者控制的網域名稱，因此 IP 字面值可以直接接受。

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};
use std::{
    net::{Ipv4Addr, Ipv6Addr},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

/// 拒絕警告的最短間隔；期間內的次數併入下一行。
const LOG_INTERVAL: Duration = Duration::from_secs(60);
const LOGGED_HOST_CHARS: usize = 80;

const REJECTED: &str = "此服務不接受這個主機名稱（HTTP 421）。

若你是用網域名稱或透過反向代理開啟本服務，管理員需把該網域名稱加入環境變數 CRACAMOLE_ALLOWED_HOSTS，然後重新啟動服務（Docker Compose：修改 .env 後重新執行 up -d）。
只填主機名稱，不含 http://、連接埠或路徑；多個名稱以逗號分隔；國際化網域填 punycode（xn-- 開頭）。
例如：CRACAMOLE_ALLOWED_HOSTS=cracamole.example.com

反向代理須保留瀏覽器送出的 Host。以 localhost 或 IP 位址開啟不需設定。
";

/// 去掉結尾的一個點後，是否為合法的主機名稱（不含連接埠）。
fn is_host_name(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// 解析 `CRACAMOLE_ALLOWED_HOSTS`：逗號分隔的主機名稱，空字串表示沒有額外名稱。
pub fn parse_allowed_hosts(value: &str) -> Result<Vec<String>, String> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    value
        .split(',')
        .map(|entry| {
            let entry = entry.trim();
            let name = entry.strip_suffix('.').unwrap_or(entry);
            if is_host_name(name) {
                Ok(name.to_ascii_lowercase())
            } else {
                Err("CRACAMOLE_ALLOWED_HOSTS 必須是逗號分隔的主機名稱（不含 http://、連接埠、路徑、萬用字元或空項目；國際化網域填 punycode）".into())
            }
        })
        .collect()
}

/// `authority`（`Host` 標頭或請求目標）是否指向允許的主機。
fn is_allowed(authority: &str, allowed: &[String]) -> bool {
    // `rest` 是主機之後的部分，只能是空的或 `:連接埠`。
    let (rest, host_allowed) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((address, rest)) = bracketed.split_once(']') else {
            return false;
        };
        (rest, address.parse::<Ipv6Addr>().is_ok())
    } else {
        let end = authority.find(':').unwrap_or(authority.len());
        let (host, rest) = authority.split_at(end);
        let host = host.strip_suffix('.').unwrap_or(host);
        // `Ipv4Addr` 只接受四段十進位，十進位整數、十六進位等寫法一律當成名稱比對。
        let host_allowed = host.parse::<Ipv4Addr>().is_ok()
            || (is_host_name(host)
                && (host.eq_ignore_ascii_case("localhost")
                    || allowed.iter().any(|name| host.eq_ignore_ascii_case(name))));
        (rest, host_allowed)
    };
    let port_valid = rest.is_empty()
        || rest.strip_prefix(':').is_some_and(|port| {
            port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
        });
    host_allowed && port_valid
}

/// 必須恰有一個合格的 `Host`；absolute-form 請求目標的 authority 也要合格。
fn check(headers: &HeaderMap, uri: &Uri, allowed: &[String]) -> bool {
    let mut hosts = headers.get_all(header::HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return false;
    };
    host.to_str().is_ok_and(|host| is_allowed(host, allowed))
        && uri
            .authority()
            .is_none_or(|authority| is_allowed(authority.as_str(), allowed))
}

pub(crate) struct HostGuard {
    allowed: Vec<String>,
    /// 上次記警告的時間，以及之後略過的次數。
    logged: Mutex<(Option<Instant>, u64)>,
}

impl HostGuard {
    pub fn new(allowed: Vec<String>) -> Self {
        Self {
            allowed,
            logged: Mutex::new((None, 0)),
        }
    }

    /// 這次拒絕是否要寫日誌；要寫時回傳之前略過的次數。
    fn should_log(&self, now: Instant) -> Option<u64> {
        let mut logged = self.logged.lock().unwrap_or_else(|e| e.into_inner());
        if logged.0.is_some_and(|last| now - last < LOG_INTERVAL) {
            logged.1 = logged.1.saturating_add(1);
            return None;
        }
        let suppressed = logged.1;
        *logged = (Some(now), 0);
        Some(suppressed)
    }
}

pub(crate) async fn require_allowed_host(
    State(guard): State<Arc<HostGuard>>,
    request: Request,
    next: Next,
) -> Response {
    // 健康檢查不讀取也不改變任何資料。
    if request.uri().path() == "/health" || check(request.headers(), request.uri(), &guard.allowed)
    {
        return next.run(request).await;
    }
    if let Some(suppressed) = guard.should_log(Instant::now()) {
        // 攻擊者可控的內容：截短，並以 Debug 格式跳脫控制字元。
        let host: String = request
            .uri()
            .authority()
            .map(|authority| authority.as_str().into())
            .or_else(|| {
                let value = request.headers().get(header::HOST)?;
                Some(String::from_utf8_lossy(value.as_bytes()))
            })
            .unwrap_or_default()
            .chars()
            .take(LOGGED_HOST_CHARS)
            .collect();
        tracing::warn!(
            "rejected request with disallowed or invalid Host {host:?} (see CRACAMOLE_ALLOWED_HOSTS); {suppressed} similar rejections not logged"
        );
    }
    (
        StatusCode::MISDIRECTED_REQUEST,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        REJECTED,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configuration_accepts_names_and_rejects_everything_else() {
        assert!(parse_allowed_hosts("").unwrap().is_empty());
        assert!(parse_allowed_hosts("  ").unwrap().is_empty());
        assert_eq!(
            parse_allowed_hosts("Cracamole.Example.COM., nas,xn--fiq228c.tw,my_host").unwrap(),
            ["cracamole.example.com", "nas", "xn--fiq228c.tw", "my_host"]
        );
        let long_label = "a".repeat(64);
        for bad in [
            "http://a.example",
            "a.example/path",
            "a.example:443",
            "*.example",
            "*",
            "a.example,",
            ",a.example",
            "a.example,,b.example",
            "user@a.example",
            "a b",
            "中文.tw",
            "[::1]",
            "::1",
            "a..example",
            "a.example..",
            ".",
            "-a.example",
            long_label.as_str(),
        ] {
            let error = parse_allowed_hosts(bad).unwrap_err();
            assert!(error.contains("CRACAMOLE_ALLOWED_HOSTS"), "{bad}");
        }
    }

    #[test]
    fn localhost_ip_literals_and_configured_names_are_allowed() {
        let allowed = parse_allowed_hosts("cracamole.example.com").unwrap();
        for good in [
            "localhost",
            "LOCALHOST:8080",
            "localhost.",
            "127.0.0.1",
            "127.0.0.1:8080",
            "192.168.1.20:65535",
            "0.0.0.0",
            "[::1]",
            "[::1]:8080",
            "[2001:db8::1]:443",
            "[::ffff:127.0.0.1]",
            "cracamole.example.com",
            "CRACAMOLE.example.com:8443",
            "cracamole.example.com.",
            "cracamole.example.com.:443",
        ] {
            assert!(is_allowed(good, &allowed), "{good}");
        }
    }

    #[test]
    fn lookalikes_and_malformed_authorities_are_rejected() {
        let allowed = parse_allowed_hosts("cracamole.example.com").unwrap();
        for bad in [
            "",
            "evil.example",
            "127.0.0.1.evil.example",
            "localhost.evil.example",
            "evil.localhost",
            "cracamole.example.com.evil.example",
            "sub.cracamole.example.com",
            "localhost..",
            "[::1].evil",
            "[::1]evil",
            "[::1]:80.evil",
            "[::1",
            "[localhost]",
            "[127.0.0.1]",
            "[fe80::1%25eth0]",
            "::1",
            "user@localhost",
            "localhost@evil.example",
            "localhost:80@evil.example",
            "localhost:",
            "localhost:+80",
            "localhost:65536",
            "localhost:80:80",
            "localhost/",
            "localhost ",
            "localhost,evil.example",
            "2130706433",
            "0x7f000001",
            "0x7f.0.0.1",
            "0177.0.0.1",
            "127.1",
            "127.0.0.256",
        ] {
            assert!(!is_allowed(bad, &allowed), "{bad}");
        }
    }

    #[test]
    fn exactly_one_host_header_and_an_allowed_request_target_are_required() {
        let relative: Uri = "/".parse().unwrap();
        let mut headers = HeaderMap::new();
        assert!(!check(&headers, &relative, &[]));
        headers.insert(header::HOST, "localhost".parse().unwrap());
        assert!(check(&headers, &relative, &[]));
        for target in ["http://evil.example/", "http://user@localhost/"] {
            assert!(!check(&headers, &target.parse().unwrap(), &[]), "{target}");
        }
        assert!(check(&headers, &"http://[::1]:80/".parse().unwrap(), &[]));
        // 允許的請求目標不能替不允許的 Host 開路。
        headers.insert(header::HOST, "evil.example".parse().unwrap());
        assert!(!check(&headers, &"http://localhost/".parse().unwrap(), &[]));
        headers.insert(header::HOST, "localhost".parse().unwrap());
        headers.append(header::HOST, "localhost".parse().unwrap());
        assert!(!check(&headers, &relative, &[]));
        headers.insert(
            header::HOST,
            axum::http::HeaderValue::from_bytes(b"localhost\xff").unwrap(),
        );
        assert!(!check(&headers, &relative, &[]));
    }

    #[tokio::test(start_paused = true)]
    async fn rejection_warnings_are_limited_to_one_per_interval() {
        let guard = HostGuard::new(Vec::new());
        assert_eq!(guard.should_log(Instant::now()), Some(0));
        for _ in 0..1000 {
            assert_eq!(guard.should_log(Instant::now()), None);
        }
        tokio::time::advance(LOG_INTERVAL).await;
        assert_eq!(guard.should_log(Instant::now()), Some(1000));
        assert_eq!(guard.should_log(Instant::now()), None);
    }
}
