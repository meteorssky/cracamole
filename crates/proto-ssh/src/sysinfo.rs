//! Pure parsing of one system information sample and its JSON form. Everything here comes from
//! the remote host and is untrusted: no input may panic, and a value that cannot be derived is
//! `None` (never a made-up zero). Nothing here logs sample content.

use std::collections::HashSet;
use std::fmt::Write;
use std::time::Duration;

/// Marker lines printed by the remote script, each followed by the section name.
pub(crate) const MARK: &str = "@@cracamole:";

const MAX_TEXT: usize = 256;
const MAX_INTERFACES: usize = 16;
const MAX_FILESYSTEMS: usize = 20;
/// `df` sources that are not storage. A deny list, so ZFS datasets (`tank/data`), btrfs and
/// other sources outside `/dev` stay. `drivers` is the Windows driver share inside WSL.
const VIRTUAL_SOURCES: &[&str] = &[
    "cgroup_root",
    "devfs",
    "devtmpfs",
    "drivers",
    "efivarfs",
    "none",
    "overlay",
    "ramfs",
    "rootfs",
    "shm",
    "snapfuse",
    "tmpfs",
    "udev",
];

#[derive(Debug, Clone, Copy, PartialEq)]
struct CpuTicks {
    total: u64,
    idle: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct Counters {
    name: String,
    rx: u64,
    tx: u64,
}

/// Cumulative counters of one sample, needed to turn the next one into rates.
#[derive(Debug, Clone, Default)]
pub(crate) struct Previous {
    cpu: Option<CpuTicks>,
    net: Option<Vec<Counters>>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Memory {
    pub total: u64,
    pub used: u64,
    pub available: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Rate {
    pub name: String,
    pub rx: f64,
    pub tx: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Filesystem {
    pub mount: String,
    pub total: u64,
    pub used: u64,
    pub available: u64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Sample {
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub kernel: Option<String>,
    pub arch: Option<String>,
    pub uptime_seconds: Option<u64>,
    pub load: Option<[f64; 3]>,
    pub cpu_count: Option<u32>,
    pub cpu_percent: Option<f64>,
    pub memory: Option<Memory>,
    /// `(total, used)` bytes.
    pub swap: Option<(u64, u64)>,
    pub network: Option<Vec<Rate>>,
    pub filesystems: Option<Vec<Filesystem>>,
}

/// Lines of the section `name`, up to the next marker.
fn section<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = &'a str> {
    text.lines()
        .skip_while(move |l| l.trim_end().strip_prefix(MARK) != Some(name))
        .skip(1)
        .take_while(|l| !l.starts_with(MARK))
        .filter(|l| !l.trim().is_empty())
}

/// Strip control characters and bound the length; empty becomes `None`.
fn clean(s: &str) -> Option<String> {
    let out: String = s
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TEXT)
        .collect();
    (!out.is_empty()).then_some(out)
}

fn os_name(text: &str) -> Option<String> {
    let value = |key: &str| {
        section(text, "os").find_map(|l| {
            let v = l.trim().strip_prefix(key)?.strip_prefix('=')?;
            clean(v.trim_matches(|c| c == '"' || c == '\''))
        })
    };
    value("PRETTY_NAME").or_else(|| value("NAME"))
}

fn non_negative(s: &str) -> Option<f64> {
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && (0.0..=1e12).contains(v))
}

fn load_average(text: &str) -> Option<[f64; 3]> {
    let mut fields = section(text, "loadavg").next()?.split_whitespace();
    let mut next = || non_negative(fields.next()?);
    Some([next()?, next()?, next()?])
}

/// `user nice system idle iowait irq softirq steal`; guest time is already part of `user`.
fn cpu_ticks(text: &str) -> Option<CpuTicks> {
    let line = section(text, "stat").find(|l| l.split_whitespace().next() == Some("cpu"))?;
    let mut ticks = CpuTicks { total: 0, idle: 0 };
    let mut count = 0;
    for (i, field) in line.split_whitespace().skip(1).take(8).enumerate() {
        let v: u64 = field.parse().ok()?;
        ticks.total = ticks.total.checked_add(v)?;
        if i == 3 || i == 4 {
            ticks.idle = ticks.idle.checked_add(v)?;
        }
        count += 1;
    }
    (count >= 4).then_some(ticks)
}

fn cpu_count(text: &str) -> Option<u32> {
    let n = section(text, "stat")
        .filter(|l| {
            l.split_whitespace()
                .next()
                .and_then(|w| w.strip_prefix("cpu"))
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .count();
    u32::try_from(n).ok().filter(|&n| n > 0)
}

fn cpu_percent(previous: CpuTicks, current: CpuTicks) -> Option<f64> {
    let total = current.total.checked_sub(previous.total)?;
    let idle = current.idle.checked_sub(previous.idle)?;
    let busy = total.checked_sub(idle)?;
    (total > 0).then(|| (busy as f64 / total as f64 * 100.0).clamp(0.0, 100.0))
}

fn meminfo(text: &str, key: &str) -> Option<u64> {
    section(text, "meminfo").find_map(|l| {
        let rest = l.strip_prefix(key)?.strip_prefix(':')?;
        rest.split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    })
}

fn memory(text: &str) -> Option<Memory> {
    let total = meminfo(text, "MemTotal").filter(|&t| t > 0)?;
    // Kernels before 3.14 have no MemAvailable.
    let available = meminfo(text, "MemAvailable").or_else(|| {
        meminfo(text, "MemFree")?
            .checked_add(meminfo(text, "Buffers")?)?
            .checked_add(meminfo(text, "Cached")?)
    })?;
    Some(Memory {
        total,
        used: total.checked_sub(available)?,
        available,
    })
}

fn swap(text: &str) -> Option<(u64, u64)> {
    let total = meminfo(text, "SwapTotal")?;
    Some((total, total.checked_sub(meminfo(text, "SwapFree")?)?))
}

fn net_counters(text: &str) -> Option<Vec<Counters>> {
    let mut seen_any = false;
    let mut out = vec![];
    for line in section(text, "net") {
        let Some((name, rest)) = line.split_once(':') else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().take(9).collect();
        let (Some(rx), Some(tx)) = (
            fields.first().and_then(|v| v.parse().ok()),
            fields.get(8).and_then(|v| v.parse().ok()),
        ) else {
            continue;
        };
        let Some(name) = clean(name) else { continue };
        seen_any = true;
        if name != "lo" && out.len() < MAX_INTERFACES {
            out.push(Counters { name, rx, tx });
        }
    }
    seen_any.then_some(out)
}

/// An interface that is new or whose counters went backwards has no rate for this sample.
fn rates(previous: &[Counters], current: &[Counters], elapsed: Duration) -> Option<Vec<Rate>> {
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 {
        return None;
    }
    Some(
        current
            .iter()
            .filter_map(|c| {
                let p = previous.iter().find(|p| p.name == c.name)?;
                Some(Rate {
                    name: c.name.clone(),
                    rx: c.rx.checked_sub(p.rx)? as f64 / seconds,
                    tx: c.tx.checked_sub(p.tx)? as f64 / seconds,
                })
            })
            .collect(),
    )
}

/// Split the first whitespace-delimited word off `s`.
fn word(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    if s.is_empty() {
        return None;
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    Some(s.split_at(end))
}

/// One `df -kP` row: `device blocks used available capacity mount`. The mount point (and, with
/// some filesystems, the device) may contain spaces, so the capacity column is the anchor.
/// Returns the device with the row.
fn df_row(line: &str) -> Option<(&str, Filesystem)> {
    let mut rest = line;
    let mut numbers: [Option<i128>; 3] = [None; 3];
    // Where each of those three words starts; the device ends before the first of them.
    let mut starts = [0; 3];
    let mut words = 0;
    while let Some((w, tail)) = word(rest) {
        rest = tail;
        let capacity = w == "-"
            || w.strip_suffix('%')
                .is_some_and(|n| n.parse::<u32>().is_ok());
        if let (true, true, [Some(total), Some(used), Some(available)]) =
            (words >= 4, capacity, numbers)
        {
            let bytes = |kib: i128| u64::try_from(kib).ok()?.checked_mul(1024);
            let filesystem = Filesystem {
                mount: clean(rest)?,
                total: bytes(total).filter(|&t| t > 0)?,
                used: bytes(used)?,
                // Reserved blocks can make df report a negative figure: nothing is available.
                available: bytes(available.max(0))?,
            };
            return Some((line[..starts[0]].trim(), filesystem));
        }
        numbers = [numbers[1], numbers[2], w.parse().ok()];
        starts = [starts[1], starts[2], line.len() - rest.len() - w.len()];
        words += 1;
    }
    None
}

fn filesystems(text: &str) -> Option<Vec<Filesystem>> {
    let mut lines = section(text, "df");
    // Without the header df did not run (skipped, missing, killed or failed).
    lines.find(|l| l.starts_with("Filesystem"))?;
    Some(real_filesystems(lines.filter_map(df_row).collect()))
}

/// `/` first and always (in a container it is an overlay); then storage only, one row per
/// source device so bind mounts do not repeat. Filtered before the limit, so that virtual
/// mounts cannot crowd out a disk.
fn real_filesystems(mut rows: Vec<(&str, Filesystem)>) -> Vec<Filesystem> {
    // The last `/` is the one in effect (`rootfs` can be listed underneath it).
    let root = rows
        .iter()
        .rposition(|(_, f)| f.mount == "/")
        .map(|i| rows.remove(i));
    let mut seen: HashSet<&str> = root.iter().map(|(source, _)| *source).collect();
    let others = rows.into_iter().filter(|(source, f)| {
        f.mount != "/"
            && !VIRTUAL_SOURCES.contains(source)
            && !source.starts_with("/dev/loop")
            && seen.insert(source)
    });
    let root = root.map(|(_, f)| f);
    root.into_iter()
        .chain(others.map(|(_, f)| f))
        .take(MAX_FILESYSTEMS)
        .collect()
}

/// Parse one sample. `previous` pairs the preceding sample's counters with the time since then.
pub(crate) fn parse(text: &str, previous: Option<(&Previous, Duration)>) -> (Sample, Previous) {
    let first = |name| section(text, name).next().and_then(clean);
    let counters = Previous {
        cpu: cpu_ticks(text),
        net: net_counters(text),
    };
    let sample = Sample {
        hostname: first("hostname"),
        os: os_name(text),
        kernel: first("kernel"),
        arch: first("arch"),
        uptime_seconds: section(text, "uptime")
            .next()
            .and_then(|l| non_negative(l.split_whitespace().next()?))
            .map(|s| s as u64),
        load: load_average(text),
        cpu_count: cpu_count(text),
        cpu_percent: previous.and_then(|(p, _)| cpu_percent(p.cpu?, counters.cpu?)),
        memory: memory(text),
        swap: swap(text),
        network: previous
            .and_then(|(p, elapsed)| rates(p.net.as_deref()?, counters.net.as_deref()?, elapsed)),
        filesystems: filesystems(text),
    };
    (sample, counters)
}

fn string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn or_null<T>(value: &Option<T>, f: impl Fn(&T) -> String) -> String {
    value.as_ref().map_or_else(|| "null".into(), f)
}

fn array<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    format!("[{}]", items.iter().map(f).collect::<Vec<_>>().join(","))
}

impl Sample {
    /// The `ok` form of the `sysinfo` instruction argument. Bounded well below the protocol's
    /// element limit by the string and list limits above.
    pub(crate) fn to_json(&self) -> String {
        let text = |v: &Option<String>| or_null(v, |s| string(s));
        format!(
            concat!(
                r#"{{"state":"ok","hostname":{},"os":{},"kernel":{},"arch":{},"#,
                r#""uptimeSeconds":{},"load":{},"cpuCount":{},"cpuPercent":{},"#,
                r#""memory":{},"swap":{},"network":{},"filesystems":{}}}"#
            ),
            text(&self.hostname),
            text(&self.os),
            text(&self.kernel),
            text(&self.arch),
            or_null(&self.uptime_seconds, u64::to_string),
            or_null(&self.load, |l| array(l, |v| format!("{v:.2}"))),
            or_null(&self.cpu_count, u32::to_string),
            or_null(&self.cpu_percent, |v| format!("{v:.1}")),
            or_null(&self.memory, |m| format!(
                r#"{{"totalBytes":{},"usedBytes":{},"availableBytes":{}}}"#,
                m.total, m.used, m.available
            )),
            or_null(&self.swap, |(total, used)| format!(
                r#"{{"totalBytes":{total},"usedBytes":{used}}}"#
            )),
            or_null(&self.network, |n| array(n, |r| format!(
                r#"{{"name":{},"rxBytesPerSecond":{:.1},"txBytesPerSecond":{:.1}}}"#,
                string(&r.name),
                r.rx,
                r.tx
            ))),
            or_null(&self.filesystems, |f| array(f, |f| format!(
                r#"{{"mount":{},"totalBytes":{},"usedBytes":{},"availableBytes":{}}}"#,
                string(&f.mount),
                f.total,
                f.used,
                f.available
            ))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn sample(sections: &[(&str, &str)]) -> String {
        let mut s = format!("noise from a shell profile\n{MARK}begin\n");
        for (name, body) in sections {
            s.push_str(&format!("\n{MARK}{name}\n{body}"));
        }
        s.push_str(&format!("\n{MARK}end\n"));
        s
    }

    fn typical(cpu: &str, rx: u64, tx: u64) -> String {
        sample(&[
            ("hostname", "web1\n"),
            ("kernel", "6.8.0-41-generic\n"),
            ("arch", "x86_64\n"),
            (
                "os",
                "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04 LTS\"\n",
            ),
            ("uptime", "3600.55 7000.00\n"),
            ("loadavg", "0.50 0.25 0.10 1/234 999\n"),
            (
                "stat",
                &format!("{cpu}\ncpu0 1 0 0 1 0 0 0 0 0 0\ncpu1 1 0 0 1 0 0 0 0 0 0\n"),
            ),
            (
                "meminfo",
                "MemTotal:  1000 kB\nMemFree: 100 kB\nMemAvailable: 400 kB\nSwapTotal: 200 kB\nSwapFree: 150 kB\n",
            ),
            (
                "net",
                &format!(
                    "Inter-|   Receive |  Transmit\n face |bytes packets|bytes packets\n    lo: 5 1 0 0 0 0 0 0 5 1 0 0 0 0 0 0\n  eth0:{rx} 1 0 0 0 0 0 0 {tx} 1 0 0 0 0 0 0\n"
                ),
            ),
            (
                "df",
                "Filesystem     1024-blocks    Used Available Capacity Mounted on\n/dev/sda1          1000     600       400      60% /\n/dev/sdb1          2000    2000       -10     101% /mnt/my disk\nnone                  0       0         0        - /empty\n",
            ),
        ])
    }

    fn json_of(s: &Sample) -> Value {
        serde_json::from_str(&s.to_json()).expect("valid JSON")
    }

    #[test]
    fn normal_sample_then_rates() {
        let (first, counters) = parse(&typical("cpu 100 0 100 800 0 0 0 0 0 0", 1000, 2000), None);
        assert_eq!(
            json_of(&first),
            json!({
                "state": "ok", "hostname": "web1", "os": "Ubuntu 24.04 LTS",
                "kernel": "6.8.0-41-generic", "arch": "x86_64", "uptimeSeconds": 3600,
                "load": [0.5, 0.25, 0.1], "cpuCount": 2, "cpuPercent": null,
                "memory": {"totalBytes": 1_024_000, "usedBytes": 614_400, "availableBytes": 409_600},
                "swap": {"totalBytes": 204_800, "usedBytes": 51_200},
                "network": null,
                "filesystems": [
                    {"mount": "/", "totalBytes": 1_024_000, "usedBytes": 614_400, "availableBytes": 409_600},
                    {"mount": "/mnt/my disk", "totalBytes": 2_048_000, "usedBytes": 2_048_000, "availableBytes": 0},
                ],
            })
        );
        let (second, _) = parse(
            &typical("cpu 200 0 100 1100 0 0 0 0 0 0", 6000, 4000),
            Some((&counters, Duration::from_secs(5))),
        );
        let v = json_of(&second);
        assert_eq!(v["cpuPercent"], json!(25.0));
        assert_eq!(
            v["network"],
            json!([{"name": "eth0", "rxBytesPerSecond": 1000.0, "txBytesPerSecond": 400.0}])
        );
    }

    #[test]
    fn busybox_df() {
        let text = sample(&[(
            "df",
            "Filesystem           1024-blocks    Used Available Capacity Mounted on\n/dev/root                 100        50        50  50% /\n",
        )]);
        let fs = parse(&text, None).0.filesystems.unwrap();
        assert_eq!(fs.len(), 1);
        assert_eq!(fs[0].mount, "/");
    }

    /// Mount points listed for the given `df` rows.
    fn mounts(rows: &str) -> Vec<String> {
        let df = format!("Filesystem 1024-blocks Used Available Capacity Mounted on\n{rows}");
        let listed = parse(&sample(&[("df", &df)]), None).0.filesystems;
        listed.unwrap().into_iter().map(|f| f.mount).collect()
    }

    #[test]
    fn wsl_lists_only_the_disk() {
        // Captured from WSL Ubuntu with `df -kPl`.
        let rows = "\
none              32921912         0  32921912       0% /usr/lib/modules/6.18.33.2-microsoft-standard-WSL2
none              32921912         4  32921908       1% /mnt/wsl
drivers          975596540 559775048 415821492      58% /usr/lib/wsl/drivers
/dev/sdd        1055762868 145020992 857038404      15% /
none              32921912        40  32921872       1% /mnt/wslg
none              32921912         0  32921912       0% /usr/lib/wsl/lib
rootfs            32916152      2772  32913380       1% /init
none              32921912      1156  32920756       1% /run
none              32921912         0  32921912       0% /run/lock
none              32921912         0  32921912       0% /run/shm
none              32921912        80  32921832       1% /mnt/wslg/versions.txt
none              32921912        80  32921832       1% /mnt/wslg/doc
tmpfs              6584380        20   6584360       1% /run/user/1000
";
        assert_eq!(mounts(rows), ["/"]);
    }

    #[test]
    fn snap_and_docker_mounts_are_hidden() {
        let rows = "\
udev 100 0 100 0% /dev
tmpfs 100 1 99 1% /run
efivarfs 100 1 99 1% /sys/firmware/efi/efivars
/dev/loop0 64 64 0 100% /snap/core22/1
/dev/loop12 40 40 0 100% /snap/snapd/2
/dev/nvme0n1p2 1000 500 500 50% /
/dev/nvme0n1p1 100 10 90 10% /boot/efi
shm 100 0 100 0% /var/lib/docker/containers/a/mounts/shm
overlay 1000 500 500 50% /var/lib/docker/overlay2/a/merged
overlay 1000 500 500 50% /var/lib/docker/overlay2/b/merged
";
        assert_eq!(mounts(rows), ["/", "/boot/efi"]);
    }

    #[test]
    fn container_root_overlay_is_kept_and_first() {
        let rows = "\
tmpfs 100 0 100 0% /dev
/dev/sda1 1000 500 500 50% /etc/hosts
/dev/sda1 1000 500 500 50% /etc/hostname
overlay 1000 500 500 50% /
";
        assert_eq!(mounts(rows), ["/", "/etc/hosts"]);
        // An initramfs-style listing has `rootfs` underneath the real root.
        assert_eq!(
            mounts("rootfs 9 1 8 12% /\n/dev/root 100 50 50 50% /\n"),
            ["/"]
        );
    }

    #[test]
    fn zfs_and_btrfs_stay_and_bind_mounts_collapse() {
        let rows = "\
rpool/ROOT/ubuntu 1000 500 500 50% /
tank 1000 1 999 1% /tank
tank/data 1000 2 998 1% /tank/data
/dev/sdb1 2000 1 1999 1% /srv
/dev/sdb1 2000 1 1999 1% /var/lib/kubelet/pods/x
/dev/mapper/vg-home 3000 1 2999 1% /home
My Pool/with space 100 1 99 1% /mnt/my pool
";
        assert_eq!(
            mounts(rows),
            ["/", "/tank", "/tank/data", "/srv", "/home", "/mnt/my pool"]
        );
    }

    #[test]
    fn virtual_mounts_cannot_crowd_out_a_disk() {
        let mut rows = String::new();
        for i in 0..30 {
            rows.push_str(&format!("tmpfs 100 0 100 0% /run/{i}\n"));
            rows.push_str(&format!("/dev/loop{i} 64 64 0 100% /snap/{i}\n"));
        }
        rows.push_str("/dev/sdz1 1000 1 999 1% /data\n/dev/sda1 1000 1 999 1% /\n");
        assert_eq!(mounts(&rows), ["/", "/data"]);
    }

    #[test]
    fn missing_fields_are_null() {
        let (s, counters) = parse(&sample(&[]), None);
        assert_eq!(s, Sample::default());
        let (s, _) = parse(&sample(&[]), Some((&counters, Duration::from_secs(1))));
        let v = json_of(&s);
        let nulls = v
            .as_object()
            .unwrap()
            .values()
            .filter(|v| v.is_null())
            .count();
        assert_eq!(nulls, 12);
    }

    #[test]
    fn counters_going_backwards_and_zero_cpu_delta() {
        let base = typical("cpu 100 0 100 800 0 0 0 0", 1000, 2000);
        let (_, counters) = parse(&base, None);
        let elapsed = Duration::from_secs(1);
        let (same, _) = parse(&base, Some((&counters, elapsed)));
        assert_eq!(same.cpu_percent, None, "no ticks elapsed");
        let (back, _) = parse(
            &typical("cpu 1 0 1 8 0 0 0 0", 10, 20),
            Some((&counters, elapsed)),
        );
        assert_eq!(back.cpu_percent, None);
        assert_eq!(back.network, Some(vec![]));
        let (no_time, _) = parse(&base, Some((&counters, Duration::ZERO)));
        assert_eq!(no_time.network, None);
    }

    #[test]
    fn hostile_values_never_panic() {
        let huge = u64::MAX.to_string();
        let long = "x".repeat(10_000);
        let interfaces: String = (0..100)
            .map(|i| format!("\"{i}\u{1b}\\: {huge} 0 0 0 0 0 0 0 {huge}\n"))
            .collect();
        let mounts: String = (0..100)
            .map(|i| format!("d{i} {huge} {huge} {huge} 1% /m{i}\ne{i} 9 9 9 9% /{long}{i}\n"))
            .collect();
        let text = sample(&[
            ("hostname", &format!("a\u{7}\u{1b}[31m\"\\{long}\n")),
            ("os", "PRETTY_NAME=\"\"\n"),
            ("uptime", "NaN inf\n"),
            ("loadavg", "-1 inf 1e400\n"),
            (
                "stat",
                &format!("cpu {huge} {huge} {huge} {huge} 1 1 1 1\n"),
            ),
            (
                "meminfo",
                &format!(
                    "MemTotal: {huge} kB\nMemAvailable: -5 kB\nSwapTotal: 1 kB\nSwapFree: 2 kB\n"
                ),
            ),
            ("net", &interfaces),
            ("df", &format!("Filesystem x\n{mounts}% % %\n1 2 3\n")),
        ]);
        let (s, _) = parse(&text, None);
        assert_eq!(s.hostname.as_ref().unwrap().chars().count(), MAX_TEXT);
        assert!(!s.hostname.as_ref().unwrap().chars().any(char::is_control));
        assert_eq!(
            (s.uptime_seconds, s.load, s.memory.clone()),
            (None, None, None)
        );
        assert_eq!((s.swap, s.os.clone()), (None, None));
        let fs = s.filesystems.as_ref().unwrap();
        assert_eq!(fs.len(), MAX_FILESYSTEMS);
        assert!(fs.iter().all(|f| f.mount.chars().count() <= MAX_TEXT));
        let (_, counters) = parse(&text, None);
        let (s, _) = parse(&text, Some((&counters, Duration::from_nanos(1))));
        assert_eq!(s.network.as_ref().unwrap().len(), MAX_INTERFACES);
        json_of(&s);
        assert!(s.to_json().chars().count() < guac_protocol::MAX_ELEMENT_LEN);
        // Arbitrary junk, including invalid markers and lone multibyte characters.
        for junk in [
            "",
            "@@cracamole:",
            "@@cracamole:df\n中 中 中 中 1% 中",
            "\u{0}:\n%",
        ] {
            parse(junk, None).0.to_json();
        }
    }
}
