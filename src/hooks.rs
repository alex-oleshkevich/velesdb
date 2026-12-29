use crate::app::App;
use crate::crypto;
use crate::events::Event;
use crate::services::Message;
use crate::value::now_ms;
use serde_json::{Value as Json, json};

/// "visits.update", "visits.*" or "*".
pub fn wants(list: &[String], table: &str, action: &str) -> bool {
    list.iter().any(|w| match w.split_once('.') {
        Some((t, a)) => t == table && (a == "*" || a == action),
        None => w == "*",
    })
}

/// The list as events name things: rules say `create`, events say `insert`.
pub fn known(schema: &crate::schema::Schema, list: &[String]) -> Result<Vec<String>, String> {
    list.iter()
        .map(|w| match w.split_once('.') {
            None if w == "*" => Ok(w.clone()),
            Some((t, a)) if schema.tables.contains_key(t) => match a {
                "create" => Ok(format!("{t}.insert")),
                "insert" | "update" | "delete" | "*" => Ok(w.clone()),
                _ => Err(format!("{w}: the action is create, update, delete or *")),
            },
            Some((t, _)) => Err(format!("no table {t}")),
            None => Err(format!("{w}: must look like visits.update")),
        })
        .collect()
}

/// Whether these events carry personal data.
pub fn personal(schema: &crate::schema::Schema, list: &[String]) -> bool {
    list.iter().any(|w| w.split_once('.').is_none_or(|(t, _)| schema.is_personal(t)))
}

pub async fn on_event(app: &App, e: &Event) -> crate::error::Result<()> {
    for r in app.db.admin_read("select id, events from _webhooks where enabled = 1", &[]).await? {
        let events: Vec<String> = serde_json::from_str(&r[1].text()).unwrap_or_default();
        if wants(&events, &e.table, &e.action) {
            let schema = app.schema();
            let row = app.scope(&schema, None).open_part(&e.table, &e.body);
            let id = format!("{}-{}", e.at.0, e.at.1);
            let p = json!({ "hook": r[0].text(), "event": { "id": id, "table": e.table, "action": e.action, "record": e.id, "row": row } });
            crate::jobs::add(app, "webhook", &p, 0, Some(&format!("hook {} {id}", r[0].text()))).await?;
        }
    }
    Ok(())
}

pub fn signature(secret: &str, at: i64, body: &str) -> String {
    format!("t={at},v1={}", crypto::hex(&crypto::hmac(secret.as_bytes(), format!("{at}.{body}").as_bytes())))
}

pub async fn deliver(app: &App, p: &Json) -> anyhow::Result<()> {
    let id = p["hook"].as_str().unwrap_or("");
    let sql = "select url, secret from _webhooks where id = $1 and enabled = 1";
    let Some(r) = app.db.admin_read(sql, &[id.into()]).await?.pop() else { return Ok(()) };
    let secret = crate::functions::unseal(app, &r[1].text())
        .ok_or_else(|| anyhow::anyhow!("the secret of the webhook cannot be opened"))?;
    let body = p["event"].to_string();
    let m = Message {
        to: r[0].text(),
        subject: format!(
            "{}.{}",
            p["event"]["table"].as_str().unwrap_or(""),
            p["event"]["action"].as_str().unwrap_or("")
        ),
        // A webhook has no page, so the header with the signature travels here.
        html: signature(&secret, now_ms() / 1000, &body),
        text: body,
    };
    crate::mail::queue_message(app, "webhook", m, None).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_names() {
        let w = |s: &str| wants(&[s.into()], "visits", "update");
        assert!(w("visits.update") && w("visits.*") && w("*"));
        assert!(!w("visits.delete") && !w("visit.*") && !w("customers.update"));
    }
}
