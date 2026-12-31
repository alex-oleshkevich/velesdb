use crate::schema::{Field, Kind};
use serde_json::{Map, Value as Json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl From<&str> for Val {
    fn from(s: &str) -> Val {
        Val::Text(s.into())
    }
}
impl From<String> for Val {
    fn from(s: String) -> Val {
        Val::Text(s)
    }
}
impl From<&String> for Val {
    fn from(s: &String) -> Val {
        Val::Text(s.clone())
    }
}
impl From<i64> for Val {
    fn from(n: i64) -> Val {
        Val::Int(n)
    }
}
impl From<bool> for Val {
    fn from(b: bool) -> Val {
        Val::Bool(b)
    }
}
impl<T: Into<Val>> From<Option<T>> for Val {
    fn from(o: Option<T>) -> Val {
        o.map_or(Val::Null, Into::into)
    }
}

impl Val {
    pub fn text(&self) -> String {
        match self {
            Val::Text(s) => s.clone(),
            Val::Int(n) => n.to_string(),
            Val::Float(n) => n.to_string(),
            Val::Bool(b) => b.to_string(),
            Val::Null => String::new(),
        }
    }
    pub fn opt(&self) -> Option<String> {
        (*self != Val::Null).then(|| self.text())
    }
    pub fn int(&self) -> i64 {
        match self {
            Val::Int(n) => *n,
            Val::Float(n) => *n as i64,
            Val::Bool(b) => i64::from(*b),
            Val::Text(s) => s.parse().unwrap_or(0),
            Val::Null => 0,
        }
    }
    pub fn truthy(&self) -> bool {
        matches!(self, Val::Bool(true)) || matches!(self, Val::Int(n) if *n != 0)
    }
}

pub fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

pub fn iso(ms: i64) -> String {
    let t = jiff::Timestamp::from_millisecond(ms).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    format!("{t:.3}")
}

/// Accepts RFC 3339 or a plain date and gives UTC with milliseconds, which sorts as text.
pub fn norm_time(s: &str) -> Result<String, String> {
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return Ok(iso(t.as_millisecond()));
    }
    let d: jiff::civil::Date = s.parse().map_err(|_| "must be a time like 2026-12-28T12:41:00Z".to_string())?;
    Ok(format!("{d}T00:00:00.000Z"))
}

pub fn norm_date(s: &str) -> Result<String, String> {
    s.parse::<jiff::civil::Date>().map(|d| d.to_string()).map_err(|_| "must be a date like 2026-12-28".into())
}

pub fn norm_clock(s: &str) -> Result<String, String> {
    let bad = || "must be a time of day like 09:30".to_string();
    let t: jiff::civil::Time = s.parse().map_err(|_| bad())?;
    if !s.starts_with(|c: char| c.is_ascii_digit()) || s.len() > 8 || t.subsec_nanosecond() != 0 {
        return Err(bad());
    }
    Ok(format!("{:02}:{:02}:{:02}", t.hour(), t.minute(), t.second()))
}

type Pattern = Arc<regex_automata::meta::Regex>;

pub fn pattern(src: &str) -> Result<Pattern, String> {
    static KNOWN: Mutex<BTreeMap<String, Pattern>> = Mutex::new(BTreeMap::new());
    let mut known = KNOWN.lock().expect("not poisoned");
    if let Some(p) = known.get(src) {
        return Ok(p.clone());
    }
    if src.len() > 500 {
        return Err("is up to 500 characters".into());
    }
    let limit = regex_automata::meta::Config::new().nfa_size_limit(Some(1 << 20));
    let build = |src: &str| {
        regex_automata::meta::Builder::new().configure(limit.clone()).build(src).map_err(|e| match e.syntax_error() {
            Some(e) => {
                let e = e.to_string();
                let last = e.lines().last().unwrap_or_default().trim_start_matches("error: ");
                format!("is not a regular expression: {last}")
            }
            None => "is too large".to_string(),
        })
    };
    // Alone first: `a)|(b` would only fit inside the brackets.
    build(src)?;
    let p = build(&format!("^(?:{src})$"))?;
    if known.len() > 1000 {
        known.clear();
    }
    let p = Arc::new(p);
    known.insert(src.into(), p.clone());
    Ok(p)
}

/// "12.3" with scale 2 becomes 1230. Extra digits are an error, not a rounding.
pub fn scaled(s: &str, scale: u32) -> Result<i64, String> {
    let (neg, digits) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    let part = part.trim_end_matches('0');
    let plain = |t: &str| t.bytes().all(|c| c.is_ascii_digit());
    if whole.is_empty() || !plain(whole) || !plain(part) {
        return Err("must be a decimal number".into());
    }
    if part.len() > scale as usize {
        return Err(format!("must have at most {scale} digits after the point"));
    }
    let all = format!("{whole}{part:0<width$}", width = scale as usize);
    let n: i64 = all.parse().map_err(|_| "is too large".to_string())?;
    if n > 999_999_999_999_999_999 {
        return Err("is too large".into());
    }
    Ok(if neg { -n } else { n })
}

pub fn unscaled(n: i64, scale: u32) -> String {
    if scale == 0 {
        return n.to_string();
    }
    let p = 10u64.pow(scale);
    let a = n.unsigned_abs();
    format!("{}{}.{:0w$}", if n < 0 { "-" } else { "" }, a / p, a % p, w = scale as usize)
}

fn text(v: &Json) -> Result<&str, String> {
    let s = v.as_str().ok_or("must be text")?;
    if s.contains('\0') { Err("must not hold a zero byte".into()) } else { Ok(s) }
}

fn within(f: &Field, n: f64, what: &str) -> Result<(), String> {
    match (f.min, f.max) {
        (Some(m), _) if n < m => Err(format!("must be at least {m}{what}")),
        (_, Some(m)) if n > m => Err(format!("must be at most {m}{what}")),
        _ => Ok(()),
    }
}

/// Checks one value and gives it in the form of the database: one value per column.
pub fn encode(f: &Field, v: &Json) -> Result<Vec<Val>, String> {
    let vals = plain(f, v)?;
    if let (Some(p), Val::Text(s)) = (&f.pattern, &vals[0])
        && !pattern(p)?.is_match(s.as_str())
    {
        return Err(format!("must match {p}"));
    }
    Ok(vals)
}

fn plain(f: &Field, v: &Json) -> Result<Vec<Val>, String> {
    if v.is_null() {
        if f.required {
            return Err("is required".into());
        }
        return Ok(vec![Val::Null; if f.kind == Kind::Point { 2 } else { 1 }]);
    }
    let one = |v: Val| Ok(vec![v]);
    match f.kind {
        Kind::Text | Kind::Link | Kind::Markdown => {
            let s = text(v)?;
            if f.required && s.is_empty() {
                return Err("is required".into());
            }
            within(f, s.chars().count() as f64, " characters")?;
            one(s.into())
        }
        Kind::Email => {
            let s = text(v)?.trim().to_lowercase();
            let ok = s.len() <= 254
                && !s.contains(char::is_whitespace)
                && s.split_once('@').is_some_and(|(a, b)| !a.is_empty() && b.len() > 2 && !b.contains('@'));
            if ok { one(s.into()) } else { Err("must be an email address".into()) }
        }
        Kind::Url => {
            let s = text(v)?;
            if s.starts_with("https://") || s.starts_with("http://") {
                one(s.into())
            } else {
                Err("must start with https:// or http://".into())
            }
        }
        Kind::Int => {
            let n = v.as_i64().ok_or("must be a whole number")?;
            within(f, n as f64, "")?;
            one(n.into())
        }
        Kind::Float => {
            let n = v.as_f64().ok_or("must be a number")?;
            within(f, n, "")?;
            one(Val::Float(n))
        }
        Kind::Decimal => {
            let s = match v {
                Json::String(s) => s.clone(),
                // The number has lost its last digits before it comes here.
                Json::Number(n) if n.is_f64() && n.to_string().chars().filter(char::is_ascii_digit).count() > 15 => {
                    return Err("has too many digits for a number, send it as text".into());
                }
                Json::Number(n) if !n.to_string().contains(['e', 'E']) => n.to_string(),
                _ => return Err("must be a decimal number".into()),
            };
            let n = scaled(&s, f.scale())?;
            within(f, n as f64 / 10f64.powi(f.scale() as i32), "")?;
            one(unscaled(n, f.scale()).into())
        }
        Kind::Bool => one(v.as_bool().ok_or("must be true or false")?.into()),
        Kind::Datetime => one(norm_time(text(v)?)?.into()),
        Kind::Date => one(norm_date(text(v)?)?.into()),
        Kind::Time => one(norm_clock(text(v)?)?.into()),
        Kind::Uuid => one(uuid::Uuid::parse_str(text(v)?).map_err(|_| "must be a UUID")?.to_string().into()),
        Kind::Json => {
            let s = v.to_string();
            if s.contains("\\u0000") {
                return Err("must not hold a zero byte".into());
            }
            one(s.into())
        }
        Kind::Choice => {
            let s = text(v)?;
            if f.choices.is_empty() || f.choices.iter().any(|c| c == s) {
                one(s.into())
            } else {
                Err(format!("must be one of {}", f.choices.join(", ")))
            }
        }
        Kind::Choices | Kind::Files => {
            let l = v.as_array().ok_or("must be a list")?;
            within(f, l.len() as f64, " values")?;
            for s in l {
                let s = text(s)?;
                if !f.choices.is_empty() && !f.choices.iter().any(|c| c == s) {
                    return Err(format!("must hold only {}", f.choices.join(", ")));
                }
            }
            one(v.to_string().into())
        }
        Kind::Point => {
            let (lon, lat) = point(v).ok_or("must be a GeoJSON point or [longitude, latitude]")?;
            if !(-180.0..=180.0).contains(&lon) || !(-90.0..=90.0).contains(&lat) {
                return Err("must be a longitude within 180 and a latitude within 90".into());
            }
            Ok(vec![Val::Float(lon), Val::Float(lat)])
        }
        Kind::Vector => {
            let l = v.as_array().ok_or("must be a list of numbers")?;
            let size = f.dimensions.unwrap_or_default() as usize;
            if l.len() != size {
                return Err(format!("must hold {size} numbers, not {}", l.len()));
            }
            let each = l.iter().map(|n| {
                // pgvector keeps four bytes, so SQLite does too.
                let n = n.as_f64().ok_or("must hold only numbers")? as f32;
                if n.is_finite() { Ok(n.to_string()) } else { Err("holds a number that is too large") }
            });
            one(format!("[{}]", each.collect::<Result<Vec<_>, _>>()?.join(",")).into())
        }
    }
}

fn point(v: &Json) -> Option<(f64, f64)> {
    let c = match v {
        Json::Object(o) if o.get("type")? == "Point" => o.get("coordinates")?,
        Json::Array(_) => v,
        _ => return None,
    };
    let c = c.as_array().filter(|c| c.len() == 2)?;
    Some((c[0].as_f64()?, c[1].as_f64()?))
}

pub fn check(f: &Field, v: &Json) -> Result<(), String> {
    encode(f, v).map(drop)
}

/// The value of a field as the API shows it, from the values of its columns.
pub fn decode(f: &Field, v: &[Val]) -> Json {
    if v[0] == Val::Null {
        return Json::Null;
    }
    match f.kind {
        Kind::Int => v[0].int().into(),
        Kind::Float => match &v[0] {
            Val::Float(n) => (*n).into(),
            other => other.int().into(),
        },
        Kind::Bool => v[0].truthy().into(),
        Kind::Decimal => match &v[0] {
            Val::Int(n) => unscaled(*n, f.scale()).into(),
            other => other.text().into(),
        },
        Kind::Json | Kind::Choices | Kind::Files => serde_json::from_str(&v[0].text()).unwrap_or(Json::Null),
        Kind::Point => {
            let num = |v: &Val| if let Val::Float(n) = v { *n } else { v.int() as f64 };
            serde_json::json!({ "type": "Point", "coordinates": [num(&v[0]), num(&v[1])] })
        }
        Kind::Vector => {
            let l: Vec<f64> = serde_json::from_str(&v[0].text()).unwrap_or_default();
            // Postgres writes 1e+10 and SQLite 10000000000, the answers have to be the same.
            let one = |n: f64| if n.fract() == 0.0 && n.abs() < 9e15 { Json::from(n as i64) } else { n.into() };
            l.into_iter().map(one).collect()
        }
        _ => v[0].text().into(),
    }
}

pub type Row = Map<String, Json>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vector_has_its_size_and_four_byte_numbers() {
        let f = Field { dimensions: Some(3), ..Field::of(Kind::Vector) };
        let v = encode(&f, &serde_json::json!([0.1, -2, 1e10])).unwrap();
        assert_eq!(v, vec!["[0.1,-2,10000000000]".into()]);
        assert_eq!(decode(&f, &v), serde_json::json!([0.1, -2, 10_000_000_000i64]));
        assert_eq!(decode(&f, &["[0.1,-2,1e+10]".into()]), decode(&f, &v), "as Postgres writes it");
        for bad in
            [serde_json::json!([1, 2]), serde_json::json!([1, 2, "3"]), serde_json::json!([1, 2, 1e39]), "x".into()]
        {
            assert!(encode(&f, &bad).is_err(), "{bad}");
        }
    }
    use serde_json::json;

    #[test]
    fn decimals_never_round() {
        assert_eq!(scaled("185", 2), Ok(18500));
        assert_eq!(scaled("-0.05", 2), Ok(-5));
        assert_eq!(scaled("1.500", 1), Ok(15));
        assert!(scaled("1.005", 2).is_err());
        assert!(scaled("1e5", 2).is_err());
        assert!(scaled("99999999999999999999", 2).is_err());
        assert_eq!(unscaled(-5, 2), "-0.05");
        assert_eq!(unscaled(18500, 2), "185.00");
    }

    #[test]
    fn values_are_checked_and_normalized() {
        let t = |kind, v: Json| encode(&Field::of(kind), &v);
        assert_eq!(t(Kind::Email, json!(" Anna@Mail.de ")), Ok(vec!["anna@mail.de".into()]));
        assert!(t(Kind::Email, json!("a@@b.de")).is_err());
        assert_eq!(t(Kind::Datetime, json!("2026-12-31T16:30:00+01:00")), Ok(vec!["2026-12-31T15:30:00.000Z".into()]));
        assert_eq!(t(Kind::Point, json!([13.4, 52.5])), Ok(vec![Val::Float(13.4), Val::Float(52.5)]));
        assert!(t(Kind::Point, json!([13.4, 152.5])).is_err());
        assert!(t(Kind::Text, json!("a\0b")).is_err());
        assert!(t(Kind::Int, json!(1.5)).is_err());
        assert!(t(Kind::Url, json!("javascript:alert(1)")).is_err());
        assert_eq!(t(Kind::Time, json!("09:30")), Ok(vec!["09:30:00".into()]));
        assert!(t(Kind::Time, json!("24:30")).is_err());
        assert!(t(Kind::Time, json!("2026-12-28T09:30")).is_err());
        let id = "0190163D-8694-739B-AEA5-966C26F8AD91";
        assert_eq!(t(Kind::Uuid, json!(id)), Ok(vec![id.to_lowercase().into()]));
    }

    #[test]
    fn a_pattern_fits_the_whole_text() {
        let f = Field { pattern: Some("[A-Z]{2}|x".into()), ..Field::of(Kind::Text) };
        assert!(encode(&f, &json!("DE")).is_ok() && encode(&f, &Json::Null).is_ok());
        for bad in ["DEU", "xx", "DE\n", "de"] {
            assert!(encode(&f, &json!(bad)).is_err(), "{bad}");
        }
        assert!(pattern("a)|(b").is_err() && pattern("(?:a{1000}){1000}").is_err() && pattern("(").is_err());
    }
}
