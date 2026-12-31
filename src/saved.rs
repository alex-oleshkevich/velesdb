//! Saved queries: the types of their parameters and the answers that are kept for a while.
use crate::value::{Val, norm_date, norm_time, now_ms};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio_postgres::types::Type;

pub const LONGEST: i64 = 86_400;
/// Filled by the server. A caller must not be able to give a value that looks like one of these.
const OWN: [&str; 2] = ["auth.id", "auth.role"];

/// The type of a parameter, written after its name: `day:date`. Without one it is a text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Text,
    Int,
    Float,
    Bool,
    Date,
    Datetime,
}

impl Kind {
    fn of(s: &str) -> Option<Kind> {
        Some(match s {
            "text" => Kind::Text,
            "int" => Kind::Int,
            "float" => Kind::Float,
            "bool" => Kind::Bool,
            "date" => Kind::Date,
            "datetime" => Kind::Datetime,
            _ => return None,
        })
    }

    pub fn pg(self) -> Type {
        match self {
            Kind::Text => Type::TEXT,
            Kind::Int => Type::INT8,
            Kind::Float => Type::FLOAT8,
            Kind::Bool => Type::BOOL,
            Kind::Date => Type::DATE,
            Kind::Datetime => Type::TIMESTAMPTZ,
        }
    }

    pub fn read(self, s: &str) -> Result<Val, String> {
        match self {
            Kind::Text => Ok(s.into()),
            Kind::Int => s.parse::<i64>().map(Val::Int).map_err(|_| "must be a whole number".into()),
            Kind::Float => {
                let n = s.parse::<f64>().ok().filter(|n| n.is_finite());
                n.map(Val::Float).ok_or_else(|| "must be a number".into())
            }
            Kind::Bool => s.parse::<bool>().map(Val::Bool).map_err(|_| "must be true or false".into()),
            Kind::Date => norm_date(s).map(Val::Text),
            Kind::Datetime => norm_time(s).map(Val::Text),
        }
    }
}

/// The name and the type of a parameter that is being saved.
pub fn param(p: &str) -> Result<(&str, Kind), String> {
    let (name, kind) = p.split_once(':').unwrap_or((p, "text"));
    let kind = Kind::of(kind).ok_or_else(|| format!("{p}: the type is text, int, float, bool, date or datetime"))?;
    if OWN.contains(&p) {
        return Ok((p, Kind::Text));
    }
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(format!("{p}: a name has letters, digits and _, and the server fills only auth.id and auth.role"));
    }
    Ok((name, kind))
}

/// The same for one saved before names were checked.
pub fn stored(p: &str) -> (&str, Kind) {
    param(p).unwrap_or((p, Kind::Text))
}

const ROOM: usize = 64 * 1024 * 1024;

/// Answers of saved queries, in memory only. The key names who asked and all that changes the answer.
#[derive(Default)]
pub struct Answers(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    round: u64,
    size: usize,
    list: HashMap<String, (i64, Arc<str>)>,
}

impl Kept {
    fn empty(&mut self) {
        self.list.clear();
        self.size = 0;
    }
}

impl Answers {
    pub fn get(&self, key: &str) -> Option<Arc<str>> {
        let k = self.0.lock().expect("not poisoned");
        k.list.get(key).filter(|(until, _)| *until > now_ms()).map(|(_, body)| body.clone())
    }

    /// Taken before the query runs: an answer older than the last `clear` must not come back.
    pub fn round(&self) -> u64 {
        self.0.lock().expect("not poisoned").round
    }

    pub fn put(&self, round: u64, key: String, body: Arc<str>, until: i64) {
        let mut k = self.0.lock().expect("not poisoned");
        let size = |key: &str, body: &str| key.len() + body.len();
        let new = size(&key, &body);
        if k.round != round || new > ROOM / 16 {
            return;
        }
        if k.size + new > ROOM {
            let now = now_ms();
            k.list.retain(|_, (until, _)| *until > now);
            k.size = k.list.iter().map(|(key, (_, body))| size(key, body)).sum();
            if k.size + new > ROOM {
                k.empty();
            }
        }
        let old = k.list.get(&key).map_or(0, |(_, body)| size(&key, body));
        k.size = k.size + new - old;
        k.list.insert(key, (until, body));
    }

    pub fn clear(&self) {
        let mut k = self.0.lock().expect("not poisoned");
        k.round += 1;
        k.empty();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_of_another_type_is_refused() {
        for (k, good, bad) in [
            (Kind::Int, "-7", "7.5"),
            (Kind::Float, "7.5", "inf"),
            (Kind::Bool, "true", "1"),
            (Kind::Date, "2026-12-28", "2026-02-30"),
            (Kind::Datetime, "2026-12-28T12:00:00+02:00", "noon"),
        ] {
            assert!(k.read(good).is_ok() && k.read(bad).is_err() && k.read("").is_err(), "{k:?}");
        }
        assert_eq!(param("day:date"), Ok(("day", Kind::Date)));
        assert_eq!(param("auth.id"), Ok(("auth.id", Kind::Text)));
        for bad in ["", "day:", "day:month", ":int", "auth.company", "auth.id:int", "a b"] {
            assert!(param(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn answers_end_and_do_not_outgrow_their_room() {
        let a = Answers::default();
        let far = now_ms() + 60_000;
        a.put(a.round(), "k".into(), "old".into(), now_ms() - 1);
        assert_eq!(a.get("k"), None);
        let before = a.round();
        a.clear();
        a.put(before, "k".into(), "of before".into(), far);
        assert_eq!(a.get("k"), None);
        let big: Arc<str> = "x".repeat(ROOM / 20).into();
        for n in 0..50 {
            a.put(a.round(), n.to_string(), big.clone(), far);
            assert!(a.0.lock().unwrap().size <= ROOM);
        }
        assert_eq!(a.get("49"), Some(big));
    }
}
