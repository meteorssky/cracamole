//! 登入限流：每個來源只計失敗，另以全域失敗速率加入漸進延遲。
//!
//! 所有方法都由呼叫端傳入 `now`，本身不取時間、不睡眠，也不持有任何額度。

use std::{
    collections::{HashMap, VecDeque},
    net::{IpAddr, Ipv6Addr},
    time::{Duration, Instant},
};

const WINDOW: Duration = Duration::from_secs(60);
/// 每個來源在 [`WINDOW`] 內可失敗的次數。
pub(crate) const MAX_FAILURES: usize = 10;
pub(crate) const MAX_SOURCES: usize = 1024;
/// 全域失敗超過此數後開始延遲。
const DELAY_THRESHOLD: usize = 30;
const DELAY_STEP: Duration = Duration::from_millis(100);
const MAX_DELAY: Duration = Duration::from_secs(2);
/// 超過這個數量的失敗不會讓延遲更長，因此不需保存。
const GLOBAL_KEPT: usize =
    DELAY_THRESHOLD + (MAX_DELAY.as_millis() / DELAY_STEP.as_millis()) as usize;

/// IPv4 用完整位址；IPv4-mapped IPv6 視為 IPv4；其他 IPv6 以 /64 為一個來源。
pub(crate) fn source_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() & (u128::MAX << 64))),
        v4 => v4,
    }
}

/// 驗證前預扣的一次失敗額度。
pub(crate) struct Reservation {
    key: IpAddr,
    id: u64,
}

#[derive(Default)]
pub(crate) struct Limiter {
    /// 每個來源尚在期限內的失敗與預扣，依時間排列。
    sources: HashMap<IpAddr, VecDeque<(u64, Instant)>>,
    /// 全域最近的已確認失敗。
    failures: VecDeque<Instant>,
    next_id: u64,
}

impl Limiter {
    /// 預扣一次額度；`None` 表示這個來源已達上限。
    pub fn reserve(&mut self, ip: IpAddr, now: Instant) -> Option<Reservation> {
        let key = source_key(ip);
        if !self.sources.contains_key(&key) && self.sources.len() >= MAX_SOURCES {
            // 只有新來源遇到滿表時才掃描一次，淘汰最久沒有嘗試的來源。
            let oldest = self
                .sources
                .iter()
                .min_by_key(|(_, entries)| entries.back().map(|(_, at)| *at))
                .map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                self.sources.remove(&oldest);
            }
        }
        let entries = self.sources.entry(key).or_default();
        while entries
            .front()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= WINDOW)
        {
            entries.pop_front();
        }
        if entries.len() >= MAX_FAILURES {
            return None;
        }
        self.next_id += 1;
        entries.push_back((self.next_id, now));
        Some(Reservation {
            key,
            id: self.next_id,
        })
    }

    /// 驗證成功：清除這個來源的計數。
    pub fn succeed(&mut self, reservation: Reservation) {
        self.sources.remove(&reservation.key);
    }

    /// 沒有真正驗證（忙碌或內部錯誤）：退還預扣。
    pub fn refund(&mut self, reservation: Reservation) {
        if let Some(entries) = self.sources.get_mut(&reservation.key) {
            entries.retain(|(id, _)| *id != reservation.id);
            if entries.is_empty() {
                self.sources.remove(&reservation.key);
            }
        }
    }

    /// 驗證失敗：預扣保留在來源上，另計入全域速率。
    pub fn fail(&mut self, now: Instant) {
        if self.failures.len() >= GLOBAL_KEPT {
            self.failures.pop_front();
        }
        self.failures.push_back(now);
    }

    /// 下一次驗證前應等待的時間。
    pub fn delay(&self, now: Instant) -> Duration {
        let recent = self
            .failures
            .iter()
            .filter(|at| now.saturating_duration_since(**at) < WINDOW)
            .count();
        let excess = recent.saturating_sub(DELAY_THRESHOLD) as u32;
        (DELAY_STEP * excess).min(MAX_DELAY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }
    fn exhaust(limiter: &mut Limiter, address: &str, now: Instant) {
        for _ in 0..MAX_FAILURES {
            assert!(limiter.reserve(ip(address), now).is_some());
        }
        assert!(limiter.reserve(ip(address), now).is_none());
    }

    #[test]
    fn source_keys_normalize_mapped_addresses_and_group_ipv6_by_64() {
        assert_eq!(source_key(ip("192.0.2.1")), ip("192.0.2.1"));
        assert_eq!(source_key(ip("::ffff:192.0.2.1")), ip("192.0.2.1"));
        assert_eq!(
            source_key(ip("2001:db8:1:2:aaaa:bbbb:cccc:dddd")),
            ip("2001:db8:1:2::")
        );
        assert_ne!(
            source_key(ip("2001:db8:1:2::1")),
            source_key(ip("2001:db8:1:3::1"))
        );
    }

    #[test]
    fn one_ipv6_64_and_a_mapped_ipv4_share_their_quota() {
        let now = Instant::now();
        let mut limiter = Limiter::default();
        for host in 0..MAX_FAILURES {
            let address = ip(&format!("2001:db8::{host:x}"));
            assert!(limiter.reserve(address, now).is_some());
        }
        assert!(limiter.reserve(ip("2001:db8::ffff"), now).is_none());
        assert!(limiter.reserve(ip("2001:db8:0:1::1"), now).is_some());

        exhaust(&mut limiter, "192.0.2.1", now);
        assert!(limiter.reserve(ip("::ffff:192.0.2.1"), now).is_none());
        assert!(limiter.reserve(ip("::ffff:192.0.2.2"), now).is_some());
    }

    #[test]
    fn the_window_slides_and_rejections_do_not_extend_it() {
        let start = Instant::now();
        let mut limiter = Limiter::default();
        exhaust(&mut limiter, "192.0.2.1", start);
        let almost = start + WINDOW - Duration::from_millis(1);
        assert!(limiter.reserve(ip("192.0.2.1"), almost).is_none());
        exhaust(&mut limiter, "192.0.2.1", start + WINDOW);
    }

    #[test]
    fn success_clears_the_source_and_a_refund_returns_one_reservation() {
        let now = Instant::now();
        let mut limiter = Limiter::default();
        let address = ip("192.0.2.1");
        for _ in 0..MAX_FAILURES - 1 {
            limiter.reserve(address, now).unwrap();
        }
        let correct = limiter.reserve(address, now).unwrap();
        limiter.succeed(correct);
        assert!(limiter.sources.is_empty());

        for _ in 0..MAX_FAILURES - 1 {
            limiter.reserve(address, now).unwrap();
        }
        let busy = limiter.reserve(address, now).unwrap();
        assert!(limiter.reserve(address, now).is_none());
        limiter.refund(busy);
        assert!(limiter.reserve(address, now).is_some());
        assert!(limiter.reserve(address, now).is_none());

        let only = limiter.reserve(ip("192.0.2.2"), now).unwrap();
        limiter.refund(only);
        assert!(!limiter.sources.contains_key(&ip("192.0.2.2")));
    }

    #[test]
    fn a_full_table_evicts_the_oldest_source_and_never_grows() {
        let start = Instant::now();
        let mut limiter = Limiter::default();
        let address = |n: usize| IpAddr::from([10, 0, (n >> 8) as u8, n as u8]);
        for n in 0..MAX_SOURCES {
            let at = start + Duration::from_millis(n as u64);
            assert!(limiter.reserve(address(n), at).is_some());
        }
        // 第 0 個來源最近又嘗試過，最舊的是第 1 個。
        let later = start + Duration::from_secs(5);
        limiter.reserve(address(0), later).unwrap();
        assert_eq!(limiter.sources.len(), MAX_SOURCES);
        assert!(limiter.reserve(address(MAX_SOURCES), later).is_some());
        assert_eq!(limiter.sources.len(), MAX_SOURCES);
        assert!(limiter.sources.contains_key(&address(0)));
        assert!(!limiter.sources.contains_key(&address(1)));
        assert!(limiter.sources.contains_key(&address(MAX_SOURCES)));
    }

    #[test]
    fn global_failures_delay_progressively_up_to_the_cap_then_recover() {
        let start = Instant::now();
        let mut limiter = Limiter::default();
        for _ in 0..DELAY_THRESHOLD {
            limiter.fail(start);
        }
        assert_eq!(limiter.delay(start), Duration::ZERO);
        limiter.fail(start);
        assert_eq!(limiter.delay(start), DELAY_STEP);
        for _ in 0..9 {
            limiter.fail(start);
        }
        assert_eq!(limiter.delay(start), DELAY_STEP * 10);
        for _ in 0..1000 {
            limiter.fail(start);
        }
        assert_eq!(limiter.delay(start), MAX_DELAY);
        assert_eq!(limiter.failures.len(), GLOBAL_KEPT);
        assert_eq!(
            limiter.delay(start + WINDOW - Duration::from_millis(1)),
            MAX_DELAY
        );
        assert_eq!(limiter.delay(start + WINDOW), Duration::ZERO);
    }
}
