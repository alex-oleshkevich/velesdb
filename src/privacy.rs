use crate::db::Tx;
use crate::error::Result;
use crate::jobs;
use crate::schema::{Kind, OnDelete, Schema, USERS};
use crate::sql::{Dialect, ident};
use crate::value::Val;
use serde_json::{Value as Json, json};
use std::collections::BTreeSet;
use std::collections::btree_map::{BTreeMap, Entry};

/// A person who is being deleted, as the service tables know them.
pub struct Leaving {
    id: String,
    email: String,
    since: i64,
}

/// Rows deleted by this transaction: the person and everything that went with them.
fn gone(d: Dialect) -> &'static str {
    match d {
        Dialect::Sqlite => "select table_name, record_id from _events where action = 'delete' and seq > $1",
        Dialect::Postgres => {
            "select table_name, record_id from _events where action = 'delete' and seq > $1 and xid = pg_current_xact_id()"
        }
    }
}

type Rows = BTreeMap<String, BTreeSet<String>>;

/// Every link of the schema: its table, its name, the table it leads to and what happens to its row.
fn links(s: &Schema) -> impl Iterator<Item = (&String, &String, &String, OnDelete)> {
    let fields = s.tables.iter().flat_map(|(tn, t)| t.fields.iter().map(move |(n, f)| (tn, n, f)));
    fields.filter(|(.., f)| f.kind == Kind::Link).filter_map(|(tn, n, f)| Some((tn, n, f.to.as_ref()?, f.on_delete)))
}

/// Whether deleting a row of this table can delete people.
pub fn takes_people(schema: &Schema, table: &str) -> bool {
    let mut from = BTreeSet::from([USERS]);
    loop {
        let more: Vec<&str> = links(schema)
            .filter(|(tn, _, to, d)| {
                *d == OnDelete::Cascade && from.contains(tn.as_str()) && !from.contains(to.as_str())
            })
            .map(|l| l.2.as_str())
            .collect();
        if more.is_empty() {
            return from.contains(table);
        }
        from.extend(more);
    }
}

/// Whether SQL holds this address and not only a longer one that ends or starts like it. Both are in lower case.
fn names(sql: &str, email: &str) -> bool {
    let quoted = [email.to_string(), email.replace('\'', "''"), email.replace('\'', "\\'")];
    quoted.iter().any(|w| {
        sql.match_indices(w.as_str()).any(|(n, _)| {
            let mut head = &sql[..n];
            // Signs that SQL puts around a text, such as = $ | * / -- and one quote, end an address here.
            while !head.ends_with("--")
                && let Some(h) = head
                    .strip_suffix("''")
                    .or_else(|| head.strip_suffix("\\'"))
                    .or_else(|| head.strip_suffix(|c| "!#%&+-.?^_`{}~".contains(c)))
            {
                head = h;
            }
            // An escape such as \n, or \m in a pattern.
            let escape = head.strip_suffix(|c: char| c.is_ascii_alphabetic()).is_some_and(|h| h.ends_with('\\'));
            let after = &sql[n + w.len()..];
            let tail = after.trim_start_matches(['.', '-', '_']);
            let comment = after[..after.len() - tail.len()].contains("--");
            (escape || !head.ends_with(char::is_alphanumeric)) && (comment || !tail.starts_with(char::is_alphanumeric))
        })
    })
}

/// Deletes what the history of SQL says about addresses the person no longer has, and about the person who is gone.
/// SQL of a developer changes and deletes people too, so the events tell the addresses.
pub async fn forget_sql(tx: &mut Tx, id: &str, email: &str) -> Result<()> {
    let mut words = BTreeSet::from([email.to_string()]);
    let sql =
        "select cast(body as text), cast(before as text) from _events where table_name = 'users' and record_id = $1";
    for v in tx.query(sql, &[id.into()]).await?.iter().flatten() {
        let row: Json = serde_json::from_str(&v.text()).unwrap_or_default();
        words.extend(row["email"].as_str().map(str::to_string));
    }
    if tx.query("select 1 from \"users\" where \"id\" = $1", &[id.into()]).await?.is_empty() {
        let sql = "delete from _sql_history where replace(lower(sql), lower($1), '') <> lower(sql)";
        tx.query(sql, &[id.into()]).await?;
    }
    for w in words.iter().map(|w| w.to_lowercase()).filter(|w| !w.is_empty()) {
        // The person still has it, or somebody else took it.
        if !tx.query("select 1 from \"users\" where lower(\"email\") = $1", &[w.clone().into()]).await?.is_empty() {
            continue;
        }
        // The part after the last apostrophe is the same however SQL writes them.
        let part = w.rsplit('\'').next().unwrap_or(&w);
        let sql = "select id, sql from _sql_history where replace(lower(sql), $1, '') <> lower(sql)";
        for r in tx.query(sql, &[part.into()]).await? {
            if names(&r[1].text().to_lowercase(), &w) {
                tx.query("delete from _sql_history where id = $1", &[r[0].int().into()]).await?;
            }
        }
    }
    Ok(())
}

/// Rows of the trash that would have gone together with these, had they not been deleted before.
async fn in_trash(tx: &mut Tx, schema: &Schema, gone: Vec<Vec<Val>>) -> Result<Rows> {
    let (mut found, mut new) = (Rows::new(), Rows::new());
    for r in gone {
        new.entry(r[0].text()).or_default().insert(r[1].text());
    }
    let mut seen = new.clone();
    // Read once: rows of a table may hang on each other in a long chain.
    let mut known: BTreeMap<(&String, &String), BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let body = if tx.dialect() == Dialect::Postgres { "h.body::jsonb" } else { "h.body" };
    while !new.is_empty() {
        let mut next = Rows::new();
        for (tn, n, to, _) in links(schema).filter(|l| l.3 == OnDelete::Cascade) {
            let Some(list) = new.get(to) else { continue };
            if let Entry::Vacant(e) = known.entry((tn, n)) {
                // As it was deleted last: before that it may have been brought back and given to somebody else.
                let sql = format!(
                    "select {body} ->> '{n}', h.record_id from _history h where h.table_name = $1 and h.action = 'delete' and {body} ->> '{n}' is not null
                     and not exists (select 1 from {} t where t.\"id\" = h.record_id)
                     and not exists (select 1 from _history l where l.table_name = $1 and l.record_id = h.record_id and l.id > h.id)",
                    ident(tn)
                );
                let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for r in tx.query(&sql, &[tn.into()]).await? {
                    by.entry(r[0].text()).or_default().push(r[1].text());
                }
                e.insert(by);
            }
            for id in list.iter().filter_map(|id| known[&(tn, n)].get(id)).flatten() {
                if seen.entry(tn.clone()).or_default().insert(id.clone()) {
                    found.entry(tn.clone()).or_default().insert(id.clone());
                    next.entry(tn.clone()).or_default().insert(id.clone());
                }
            }
        }
        new = next;
    }
    Ok(found)
}

impl Leaving {
    pub async fn of(tx: &mut Tx, id: &str) -> Result<Leaving> {
        let email = tx.query("select \"email\" from \"users\" where \"id\" = $1", &[id.into()]).await?;
        let since = tx.query("select coalesce(max(seq), 0) from _events", &[]).await?[0][0].int();
        Ok(Leaving { id: id.into(), email: email.first().map(|r| r[0].text()).unwrap_or_default(), since })
    }

    /// The audit keeps who did what to which id, without the details.
    pub async fn forget(self, tx: &mut Tx, schema: &Schema) -> Result<()> {
        let pg = tx.dialect() == Dialect::Postgres;
        let gone = gone(tx.dialect());
        let (id, email, since) = (&self.id, &self.email, self.since);
        // Before the events lose their bodies. The own history went with the account.
        forget_sql(tx, id, email).await?;
        let now = tx.query(gone, &[since.into()]).await?;
        let ids =
            if pg { "select jsonb_array_elements_text($2::text::jsonb)" } else { "select value from json_each($2)" };
        // The last events stay for a minute: listeners must learn that the rows are gone, and that needs the rules.
        let mut last: Vec<i64> = Vec::new();
        let trash = in_trash(tx, schema, now).await?;
        let records: Vec<String> = trash.values().flatten().cloned().collect();
        for (table, list) in trash {
            let p = [table.into(), json!(list).to_string().into()];
            let find =
                format!("select seq from _events where table_name = $1 and action = 'delete' and record_id in ({ids})");
            last.extend(tx.query(&find, &p).await?.iter().map(|r| r[0].int()));
            for act in [
                "delete from _history where true",
                "update _events set body = '{}', before = null where action <> 'delete'",
                "update _files set table_name = null, record_id = null, field = null, created_at = 0 where true",
            ] {
                tx.query(&format!("{act} and table_name = $1 and record_id in ({ids})"), &p).await?;
            }
        }
        tx.query(
            &format!(
                "update _events set body = '{{}}', before = null where seq <= $1 and (table_name, record_id) in ({gone})"
            ),
            &[since.into()],
        )
        .await?;
        tx.query(
            &format!(
                "update _files set created_at = 0, owner = null where owner = $2 or (table_name, record_id) in ({gone})"
            ),
            &[since.into(), id.into()],
        )
        .await?;
        tx.query(&format!("delete from _history where (table_name, record_id) in ({gone})"), &[since.into()]).await?;
        for (tn, n, ..) in links(schema).filter(|l| l.2 == USERS) {
            let t = &schema.tables[tn];
            let copies =
                t.fields.iter().filter(|(_, f)| f.computed.as_ref().is_some_and(|src| t.sources(src).contains(n)));
            // Clear the link last, since it identifies the versions that hold a copy.
            for field in copies.map(|(k, _)| k).chain([n]) {
                let (set, at) = if pg {
                    (format!("jsonb_set(body::jsonb, '{{{field}}}', 'null')::text"), "body::jsonb")
                } else {
                    (format!("json_set(body, '$.{field}', null)"), "body")
                };
                let sql = format!("update _history set body = {set} where table_name = $1 and {at} ->> '{n}' = $2");
                tx.query(&sql, &[tn.into(), id.into()]).await?;
            }
        }
        tx.query(
            &format!(
                "update _files set table_name = null, record_id = null, field = null where (table_name, record_id) in ({gone})"
            ),
            &[since.into()],
        )
        .await?;
        tx.query("delete from _inbox where recipient = $1", &[email.into()]).await?;
        tx.query("delete from _codes where user_id = $1 or email = $2", &[id.into(), email.into()]).await?;
        tx.query("delete from _track where person = $1", &[id.into()]).await?;
        tx.query("delete from _uploads where creator = $1", &[id.into()]).await?;
        tx.query("update _audit set detail = '{}' where target = $1", &[id.into()]).await?;
        let own = "user_id = $1 or user_id like '% as ' || $1 or user_id like $1 || ' as %'";
        tx.query(&format!("update _logs set user_id = null where {own}"), &[id.into()]).await?;
        tx.query("delete from _idempotency where key like $1 || ':%'", &[id.into()]).await?;
        let now = "select seq from _events where seq > $1 and action = 'delete'";
        last.extend(tx.query(now, &[since.into()]).await?.iter().map(|r| r[0].int()));
        jobs::add_in(tx, "forget", &json!({ "events": last, "records": records }), 60_000, None).await
    }
}

pub async fn forget_events(tx: &mut Tx, p: &Json) -> Result<()> {
    let mut records: BTreeSet<String> =
        p["records"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(str::to_string)).collect();
    for seq in p["events"].as_array().into_iter().flatten().filter_map(Json::as_i64) {
        let sql = "update _events set body = '{}', before = null where seq = $1 returning record_id";
        records.extend(tx.query(sql, &[seq.into()]).await?.iter().map(|r| r[0].text()));
    }
    if records.is_empty() {
        return Ok(());
    }
    let mut left: BTreeSet<&String> = BTreeSet::new();
    // Each table is read once, however many rows went with the person: SQLite has one writer, and this is it.
    for (table, sql) in [
        ("_jobs", "select id, payload, status from _jobs where kind in ('function', 'webhook')"),
        ("_inbox", "select id, body, status from _inbox where channel = 'webhook'"),
    ] {
        let mut after = 0i64;
        loop {
            let rows = tx.query(&format!("{sql} and id > $1 order by id limit 1000"), &[after.into()]).await?;
            // After the copies: Postgres shows what others commit in between, and a copy comes together with its job.
            let sending = "select payload from _jobs where kind = 'send' and status in ('ready', 'running')";
            let sending = tx.query(sending, &[]).await?;
            let sending: BTreeSet<i64> = sending
                .iter()
                .filter_map(|r| serde_json::from_str::<Json>(&r[0].text()).ok()?["id"].as_i64())
                .collect();
            for r in &rows {
                let id = r[0].int();
                let found = mentioned(&records, &r[1].text());
                let over = match table {
                    "_jobs" => ["done", "failed"].contains(&r[2].text().as_str()),
                    _ => !sending.contains(&id),
                };
                if found.is_empty() {
                    continue;
                } else if over {
                    tx.query(&format!("delete from {table} where id = $1"), &[id.into()]).await?;
                } else {
                    left.extend(found);
                }
            }
            match rows.last() {
                Some(r) if rows.len() == 1000 => after = r[0].int(),
                _ => break,
            }
        }
    }
    // A webhook that does not answer is tried for hours.
    if !left.is_empty() {
        jobs::add_in(tx, "forget", &json!({ "records": left }), 3_600_000, None).await?;
    }
    Ok(())
}

fn mentioned<'a>(ids: &'a BTreeSet<String>, text: &str) -> Vec<&'a String> {
    let usual = text.match_indices('-').filter_map(|(i, _)| ids.get(text.get(i.checked_sub(8)?..i + 28)?));
    // An id may have come as {..}, urn:uuid:.. or without dashes.
    usual.chain(ids.iter().filter(|id| id.len() != 36 && text.contains(id.as_str()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_is_found_in_every_form_and_place() {
        let id = "67e55044-10b1-426f-9247-bb680e5fe0c8";
        for id in [id.to_string(), format!("{{{id}}}"), format!("urn:uuid:{id}"), id.replace('-', "")] {
            let ids = BTreeSet::from([id.clone()]);
            for text in [id.clone(), format!(r#"{{"record":"{id}"}}"#), format!("ab-{id}-я"), format!("я-ab{id}cd")] {
                assert_eq!(mentioned(&ids, &text), [&id], "{text}");
            }
            assert!(mentioned(&ids, "я-67e55044-10b1-426f-9247-bb680e5fe0c9").is_empty());
        }
    }

    #[test]
    fn only_a_whole_address_is_found() {
        for sql in [
            "n@x.de",
            "email = 'n@x.de'",
            "email=$$n@x.de$$",
            "like '%n@x.de%'",
            "/*n@x.de*/",
            "--n@x.de",
            "~ 'ann@x.de|n@x.de'",
            "'{ann@x.de,n@x.de}'",
            "execute 'select 1 where email=''n@x.de'''",
            "-- ask n@x.de.",
            "select 6--n@x.de",
            "select 6 --n@x.de--old",
            r"e'a@x.de\nn@x.de'",
            r"e'\nn@x.de'",
            r"'\mn@x.de\m'",
            r"'\yn@x.de\y'",
        ] {
            assert!(names(sql, "n@x.de"), "{sql}");
        }
        for sql in [
            "'ann@x.de'",
            r"e'\nann@x.de'",
            "'a.n@x.de'",
            "'a+n@x.de'",
            "'a-n@x.de'",
            "'a_n@x.de'",
            "'o''n@x.de'",
            "e'o\\'n@x.de'",
            "'n@x.dev'",
            "'n@x.de.com'",
            "'n@x.de-a.com'",
        ] {
            assert!(!names(sql, "n@x.de"), "{sql}");
        }
        for sql in ["'o''n@x.de'", "e'o\\'n@x.de'", "$$o'n@x.de$$"] {
            assert!(names(sql, "o'n@x.de"), "{sql}");
        }
        assert!(!names("'bo''n@x.de'", "o'n@x.de"));
    }
}
