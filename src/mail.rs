use crate::app::App;
use crate::crypto;
use crate::db::Who;
use crate::error::{Error, Result};
use crate::services::{Message, Refused};
use crate::value::{Val, now_ms};
use serde_json::{Value as Json, json};

/// Letters the server itself sends. A template with the same name in the project replaces one.
pub const OWN: [(&str, &str, &str); 5] = [
    (
        "link",
        "Sign in to {{ app }}",
        "Open this link to sign in:\n{{ link }}\n\nOr type the code {{ code }}. Both work for {{ minutes }} minutes.",
    ),
    (
        "verify",
        "Confirm your address",
        "Open this link to confirm the address:\n{{ link }}\n\nOr type the code {{ code }}.",
    ),
    (
        "reset",
        "New password for {{ app }}",
        "Open this link to set a new password:\n{{ link }}\n\nOr type the code {{ code }}. Both work for {{ minutes }} minutes.\nIf you did not ask for this, do nothing.",
    ),
    ("invite", "You are invited to {{ app }}", "Open this link to join:\n{{ link }}"),
    ("alert", "{{ app }}: {{ title }}", "{{ text }}"),
];

/// Whoever reads one of these letters can sign in as its reader, so the studio must not show them.
pub fn holds_key(template: &str) -> bool {
    matches!(template, "link" | "verify" | "reset" | "invite")
}

fn is_key(app: &App, template: Option<&str>) -> bool {
    !app.config.test_services && template.is_some_and(holds_key)
}

pub const SEALED: &str = "sealed:";

fn seal_key(app: &App) -> [u8; 32] {
    crypto::derive(&app.secret, "letters")
}

pub struct Template {
    pub subject: String,
    pub text: String,
    pub html: String,
}

pub async fn template(app: &App, name: &str) -> Result<Template> {
    let r = app.db.admin_read("select subject, body, html from _templates where name = $1", &[name.into()]).await?;
    if let Some(r) = r.first() {
        return Ok(Template { subject: r[0].text(), text: r[1].text(), html: r[2].text() });
    }
    OWN.iter()
        .find(|t| t.0 == name)
        .map(|t| Template { subject: t.1.into(), text: t.2.into(), html: String::new() })
        .ok_or_else(|| Error::field("template", "does not exist"))
}

/// A missing parameter is an error here, not a hole in a letter somebody gets.
pub fn render(t: &Template, params: &Json) -> Result<Message> {
    let mut env = minijinja::Environment::new();
    env.set_undefined_behavior(minijinja::UndefinedBehavior::Strict);
    let mut out = Vec::new();
    for (name, src) in [("subject.txt", &t.subject), ("text.txt", &t.text), ("letter.html", &t.html)] {
        let made = env.render_named_str(name, src, minijinja::value::Serde(params));
        out.push(made.map_err(|e| Error::field("params", format!("{name}: {e:#}")))?);
    }
    let html = out.pop().unwrap_or_default();
    let text = out.pop().unwrap_or_default();
    // A line break in a subject would add a header.
    let subject = out.pop().unwrap_or_default().replace(['\r', '\n'], " ");
    Ok(Message { to: String::new(), subject, text, html })
}

pub async fn queue(app: &App, channel: &str, to: &str, name: &str, params: &Json) -> Result<()> {
    let mut p = params.clone();
    if let Some(o) = p.as_object_mut() {
        o.entry("app").or_insert_with(|| app.settings().name.clone().into());
    }
    let m = render(&template(app, name).await?, &p)?;
    queue_message(app, channel, Message { to: to.into(), ..m }, Some(name)).await.map(drop)
}

pub async fn queue_message(app: &App, channel: &str, m: Message, template: Option<&str>) -> Result<i64> {
    if !app.couriers.contains_key(channel) {
        return Err(Error::field("channel", "is mail, sms, push or webhook"));
    }
    let stopped =
        app.db.admin_read("select reason from _suppressed where recipient = $1", &[m.to.clone().into()]).await?;
    let status = if stopped.is_empty() { "queued" } else { "suppressed" };
    let (subject, text, html) = if is_key(app, template) {
        let all = json!([m.subject, m.text, m.html]).to_string();
        let sealed = format!("{SEALED}{}", crypto::b64(&crypto::seal(&seal_key(app), all.as_bytes())));
        (template.unwrap_or_default().to_string(), sealed, String::new())
    } else {
        (m.subject, m.text, m.html)
    };
    let mut tx = app.db.write(Who::Admin).await?;
    let r = tx
        .query(
            "insert into _inbox (channel, recipient, subject, body, html, template, status, at) values ($1, $2, $3, $4, $5, $6, $7, $8) returning id",
            &[
                channel.into(),
                m.to.into(),
                subject.into(),
                text.into(),
                html.into(),
                template.map(str::to_string).into(),
                status.into(),
                now_ms().into(),
            ],
        )
        .await?;
    let id = r[0][0].int();
    if stopped.is_empty() {
        crate::jobs::add_in(&mut tx, "send", &json!({ "id": id }), 0, None).await?;
    }
    tx.commit().await?;
    app.job_ready.notify_one();
    Ok(id)
}

/// The job behind a message. `Err` means: try again later.
pub async fn deliver(app: &App, id: i64) -> anyhow::Result<()> {
    let sql =
        "select channel, recipient, subject, body, html, template from _inbox where id = $1 and status = 'queued'";
    let Some(r) = app.db.admin_read(sql, &[id.into()]).await?.pop() else { return Ok(()) };
    let (mut subject, mut text, mut html) = (r[2].text(), r[3].text(), r[4].text());
    if is_key(app, r[5].opt().as_deref()) {
        let plain = text.strip_prefix(SEALED).and_then(crypto::unb64).and_then(|b| crypto::open(&seal_key(app), &b));
        (subject, text, html) =
            serde_json::from_slice(&plain.ok_or_else(|| anyhow::anyhow!("the letter cannot be opened"))?)?;
    }
    let m = Message { to: r[1].text(), subject, text, html };
    let courier = app.couriers.get(r[0].text().as_str()).ok_or_else(|| anyhow::anyhow!("no such channel"))?;
    let set = "update _inbox set status = $1, error = $2, tries = tries + 1, sent_at = $3 where id = $4";
    match courier.send(&m).await {
        Ok(()) => {
            app.db.admin(set, &["sent".into(), Val::Null, now_ms().into(), id.into()]).await?;
            Ok(())
        }
        Err(Refused::Forever(e)) => {
            let sql = "insert into _suppressed (recipient, reason, at) values ($1, $2, $3) on conflict do nothing";
            app.db.admin(sql, &[m.to.into(), e.clone().into(), now_ms().into()]).await?;
            app.db.admin(set, &["failed".into(), e.into(), Val::Null, id.into()]).await?;
            Ok(())
        }
        Err(Refused::Later(e)) => {
            app.db.admin(set, &["queued".into(), e.clone().into(), Val::Null, id.into()]).await?;
            anyhow::bail!(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_is_escaped_text_is_not_and_holes_are_errors() {
        let t = Template { subject: "Hi {{ n }}".into(), text: "{{ n }}".into(), html: "<b>{{ n }}</b>".into() };
        let m = render(&t, &json!({ "n": "<i>\nx" })).unwrap();
        assert_eq!((m.subject.as_str(), m.text.as_str()), ("Hi <i> x", "<i>\nx"));
        assert_eq!(m.html, "<b>&lt;i&gt;\nx</b>");
        assert!(render(&t, &json!({})).is_err());
    }
}
