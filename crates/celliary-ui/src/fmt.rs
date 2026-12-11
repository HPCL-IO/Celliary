use crate::dto::Money;

pub fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

pub fn money(m: &Money) -> String {
    let neg = m.cents < 0;
    let c = m.cents.unsigned_abs();
    let whole = group(c / 100);
    let frac = c % 100;
    let sign = if neg { "-" } else { "" };
    match m.currency.as_str() {
        "EUR" => format!("{sign}€{whole}.{frac:02}"),
        "USD" => format!("{sign}${whole}.{frac:02}"),
        "GBP" => format!("{sign}£{whole}.{frac:02}"),
        cur => format!("{sign}{whole}.{frac:02} {cur}"),
    }
}

pub fn money_short(m: &Money) -> String {
    let c = m.cents.unsigned_abs();
    let whole = group((c + 50) / 100);
    let sign = if m.cents < 0 { "-" } else { "" };
    match m.currency.as_str() {
        "EUR" => format!("{sign}€{whole}"),
        "USD" => format!("{sign}${whole}"),
        "GBP" => format!("{sign}£{whole}"),
        cur => format!("{sign}{whole} {cur}"),
    }
}

pub fn monies(list: &[Money]) -> String {
    if list.is_empty() {
        return "none".into();
    }
    list.iter().map(money_short).collect::<Vec<_>>().join(" + ")
}

pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn ago(then_ms: u64, now: u64) -> String {
    if then_ms == 0 {
        return "never".into();
    }
    if then_ms > now {
        let ahead = then_ms - now;
        return if ahead < 60_000 {
            "just now".into()
        } else {
            format!("in {}", span(ahead))
        };
    }
    let d = now - then_ms;
    if d < 10_000 {
        return "just now".into();
    }
    format!("{} ago", span(d))
}

pub fn span(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        return format!("{s} s");
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m} min");
    }
    let h = m / 60;
    if h < 48 {
        let rm = m % 60;
        return if rm == 0 || h >= 10 {
            format!("{h} h")
        } else {
            format!("{h} h {rm} min")
        };
    }
    format!("{} d", h / 24)
}

fn date(ms: u64) -> js_sys::Date {
    js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ms as f64))
}

pub fn clock(ms: u64) -> String {
    let d = date(ms);
    format!("{:02}:{:02}", d.get_hours(), d.get_minutes())
}

pub fn clock_s(ms: u64) -> String {
    let d = date(ms);
    format!(
        "{:02}:{:02}:{:02}",
        d.get_hours(),
        d.get_minutes(),
        d.get_seconds()
    )
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

pub fn day(ms: u64) -> String {
    let d = date(ms);
    format!(
        "{} {}",
        d.get_date(),
        MONTHS[(d.get_month() as usize).min(11)]
    )
}

pub fn stamp(ms: u64, now: u64) -> String {
    if ms == 0 {
        return "unknown".into();
    }
    let same_day = day(ms) == day(now) && now.abs_diff(ms) < 86_400_000;
    if same_day {
        clock(ms)
    } else {
        format!("{} {}", day(ms), clock(ms))
    }
}

pub fn local_input(ms: u64) -> String {
    let d = date(ms);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date(),
        d.get_hours(),
        d.get_minutes()
    )
}

pub fn parse_local(s: &str) -> Option<u64> {
    if s.trim().is_empty() {
        return None;
    }
    let ms = js_sys::Date::new(&wasm_bindgen::JsValue::from_str(s)).get_time();
    if ms.is_nan() { None } else { Some(ms as u64) }
}

pub fn bits(bps: u64) -> String {
    let b = bps as f64 * 8.0;
    if b >= 1e9 {
        format!("{:.1} Gbit/s", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} Mbit/s", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} kbit/s", b / 1e3)
    } else {
        format!("{b:.0} bit/s")
    }
}

pub fn mem_mb(mb: u64) -> String {
    if mb >= 1024 {
        let g = mb as f64 / 1024.0;
        if g >= 10.0 {
            format!("{g:.0} GB")
        } else {
            format!("{g:.1} GB")
        }
    } else {
        format!("{mb} MB")
    }
}

pub fn disk_gb(gb: u64) -> String {
    if gb >= 1000 {
        format!("{:.1} TB", gb as f64 / 1000.0)
    } else {
        format!("{gb} GB")
    }
}

pub fn ms(v: f64) -> String {
    if v >= 1000.0 {
        format!("{:.2} s", v / 1000.0)
    } else if v >= 10.0 {
        format!("{v:.0} ms")
    } else {
        format!("{v:.1} ms")
    }
}

pub fn rate(v: f64) -> String {
    let per_min = v * 60.0;
    if v >= 1000.0 {
        format!("{:.1}k/s", v / 1000.0)
    } else if v >= 10.0 {
        format!("{v:.0}/s")
    } else if v >= 1.0 {
        format!("{v:.1}/s")
    } else if v <= 0.0 {
        "0/s".into()
    } else if per_min >= 0.1 {
        format!("{per_min:.1}/min")
    } else {
        "<0.1/min".into()
    }
}

pub fn pct(v: f64) -> String {
    if v == 0.0 {
        "0%".into()
    } else if v < 0.1 {
        "<0.1%".into()
    } else if v < 10.0 {
        format!("{v:.1}%")
    } else {
        format!("{v:.0}%")
    }
}

pub fn title(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn words(s: &str) -> String {
    s.replace(['_', '-'], " ")
}

pub fn new_id(prefix: &str) -> String {
    let t = now_ms();
    let r = (js_sys::Math::random() * 1_679_616.0) as u64;
    format!("{prefix}-{}{}", base36(t), base36(r))
}

fn base36(mut n: u64) -> String {
    const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(D[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

pub fn valid_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && !s.ends_with('-')
}

pub fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

pub fn fuzzy(query: &str, text: &str) -> Option<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let t = text.to_lowercase();
    if let Some(pos) = t.find(&q) {
        return Some(1000 - pos as i32 * 2 - t.len() as i32 / 8);
    }
    let mut score = 0;
    let mut ti = t.char_indices().peekable();
    let mut last = 0usize;
    for qc in q.chars() {
        if qc == ' ' {
            continue;
        }
        let mut found = false;
        for (i, tc) in ti.by_ref() {
            if tc == qc {
                score += if i == last + 1 { 8 } else { 2 };
                last = i;
                found = true;
                break;
            }
        }
        if !found {
            return None;
        }
    }
    Some(score - t.len() as i32 / 8)
}

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if n < 1000 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut u = 0;
    v /= 1000.0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if v >= 100.0 {
        format!("{v:.0} {}", UNITS[u])
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

pub fn took(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        let s = (ms / 1000) % 60;
        let m = ms / 60_000;
        if m < 60 && s > 0 {
            format!("{m} min {s} s")
        } else {
            span(ms)
        }
    }
}

pub fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let head: String = s.chars().take(n).collect();
    format!("{head}…")
}
