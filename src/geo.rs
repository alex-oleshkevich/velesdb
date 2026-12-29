use crate::schema::{Field, Kind};
use crate::value::{Val, scaled};
use rusqlite::functions::FunctionFlags;

const RADIUS: f64 = 6_371_008.8;

pub fn distance(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> f64 {
    let (a, b) = (lat1.to_radians(), lat2.to_radians());
    let h = ((b - a) / 2.0).sin().powi(2) + a.cos() * b.cos() * ((lon2 - lon1).to_radians() / 2.0).sin().powi(2);
    2.0 * RADIUS * h.sqrt().min(1.0).asin()
}

pub fn in_polygon(x: f64, y: f64, shape: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let mut j = shape.len().wrapping_sub(1);
    for i in 0..shape.len() {
        let ([xi, yi], [xj, yj]) = (shape[i], shape[j]);
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

pub fn register(c: &rusqlite::Connection) -> rusqlite::Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_INNOCUOUS;
    c.create_scalar_function("geo_distance", 4, flags, |a| {
        let n = |k| a.get::<Option<f64>>(k);
        Ok(match (n(0)?, n(1)?, n(2)?, n(3)?) {
            (Some(p), Some(q), Some(r), Some(s)) => Some(distance(p, q, r, s)),
            _ => None,
        })
    })?;
    c.create_scalar_function("geo_in_polygon", 3, flags, |a| {
        let (Some(x), Some(y)) = (a.get::<Option<f64>>(0)?, a.get::<Option<f64>>(1)?) else { return Ok(None) };
        let shape: Vec<[f64; 2]> =
            serde_json::from_str(&a.get::<String>(2)?).map_err(|e| rusqlite::Error::UserFunctionError(e.into()))?;
        Ok(Some(in_polygon(x, y, &shape)))
    })?;
    c.create_scalar_function("lower", 1, flags, |a| Ok(a.get::<Option<String>>(0)?.map(|s| s.to_lowercase())))?;
    c.create_scalar_function("velesdb_convert", 3, FunctionFlags::SQLITE_UTF8, |a| {
        use rusqlite::types::ValueRef;
        let fail = |e: String| rusqlite::Error::UserFunctionError(e.into());
        let spec = |k| -> rusqlite::Result<Field> {
            serde_json::from_str(&a.get::<String>(k)?).map_err(|e| fail(e.to_string()))
        };
        let v = match a.get_raw(0) {
            ValueRef::Null => Val::Null,
            ValueRef::Integer(n) => Val::Int(n),
            ValueRef::Real(n) => Val::Float(n),
            ValueRef::Text(t) => Val::Text(String::from_utf8_lossy(t).into_owned()),
            ValueRef::Blob(_) => return Err(fail("a blob cannot be converted".into())),
        };
        let to = spec(2)?;
        match crate::migrate::convert(&spec(1)?, &to, &v).map_err(fail)? {
            Val::Text(s) if to.kind == Kind::Decimal => scaled(&s, to.scale()).map(Val::Int).map_err(fail),
            v => Ok(v),
        }
    })
}

pub const POSTGRES: &str = r#"
create or replace function velesdb.distance(lon1 float8, lat1 float8, lon2 float8, lat2 float8) returns float8
language sql immutable strict parallel safe as $$
  select 2 * 6371008.8 * asin(least(1, sqrt(
    power(sin((radians(lat2) - radians(lat1)) / 2), 2)
    + cos(radians(lat1)) * cos(radians(lat2)) * power(sin(radians(lon2 - lon1) / 2), 2))))
$$;
create or replace function velesdb.in_polygon(x float8, y float8, shape jsonb) returns boolean
language plpgsql immutable strict parallel safe as $$
declare
  inside boolean := false; n int := jsonb_array_length(shape); j int := n - 1;
  xi float8; yi float8; xj float8; yj float8;
begin
  for i in 0 .. n - 1 loop
    xi := (shape #>> array[i::text, '0'])::float8; yi := (shape #>> array[i::text, '1'])::float8;
    xj := (shape #>> array[j::text, '0'])::float8; yj := (shape #>> array[j::text, '1'])::float8;
    if (yi > y) <> (yj > y) and x < (xj - xi) * (y - yi) / (yj - yi) + xi then inside := not inside; end if;
    j := i;
  end loop;
  return inside;
end $$;
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn berlin_to_potsdam_and_over_the_date_line() {
        let d = distance(13.4050, 52.5200, 13.0645, 52.3906);
        assert!((26_900.0..27_400.0).contains(&d), "{d}");
        assert!(distance(179.9, 0.0, -179.9, 0.0) < 23_000.0);
    }

    #[test]
    fn a_hole_in_a_horseshoe_is_outside() {
        let u = [[0.0, 0.0], [3.0, 0.0], [3.0, 3.0], [2.0, 3.0], [2.0, 1.0], [1.0, 1.0], [1.0, 3.0], [0.0, 3.0]];
        assert!(in_polygon(0.5, 2.0, &u));
        assert!(!in_polygon(1.5, 2.0, &u));
    }
}
