use crate::app::{App, Config};
use crate::migrate::{Migration, Rename, RenameField};
use crate::schema::Schema;
use crate::services::Disk;
use crate::{access, admin, backup, codegen, crypto};
use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Backend server: database, API, auth, files, mail, events and studio in one binary.
#[derive(Parser)]
#[command(version, arg_required_else_help = true)]
struct Cli {
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,
    /// Never ask questions
    #[arg(long, global = true)]
    no_input: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct Run {
    /// Postgres address or a SQLite file
    #[arg(long, env = "VELESDB_DATABASE")]
    db: Option<String>,
    /// Folder for files, backups and the secret key
    #[arg(long, env = "VELESDB_DATA", default_value = "data")]
    data: PathBuf,
    #[arg(long, env = "VELESDB_LISTEN", default_value = "127.0.0.1:8090")]
    listen: SocketAddr,
    /// Address people open, like https://api.example.com
    #[arg(long, env = "VELESDB_URL")]
    url: Option<String>,
    /// Folder with migrations to apply at start
    #[arg(long, env = "VELESDB_MIGRATIONS", default_value = "migrations")]
    migrations: PathBuf,
    /// Believe the address in X-Forwarded-For, only behind your own proxy
    #[arg(long, env = "VELESDB_TRUST_PROXY")]
    trust_proxy: bool,
    /// Turn on the test sign-in provider. It lets anybody in under any name
    #[arg(long, env = "VELESDB_TEST_SERVICES")]
    test_services: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Make a project in this folder
    Init,
    /// Run the server for development, with test services
    Dev(Run),
    /// Run the server
    Serve(Run),
    /// Exit with 0 when the server on this machine answers, for a container
    Health(Run),
    #[command(subcommand)]
    Panel(PanelCmd),
    /// Make the first owner without the studio. Reads the password from stdin
    Owner {
        email: String,
        #[command(flatten)]
        s: Run,
    },
    /// Sign in to a server
    Login {
        url: String,
        #[arg(long)]
        email: Option<String>,
    },
    /// Forget the server
    Logout,
    /// Compare this folder with the server
    Status,
    #[command(subcommand)]
    Migration(MigrationCmd),
    #[command(subcommand)]
    Changes(ChangesCmd),
    #[command(subcommand)]
    Rules(RulesCmd),
    #[command(subcommand)]
    Backup(BackupCmd),
    #[command(subcommand)]
    Db(DbCmd),
    #[command(subcommand)]
    Key(KeyCmd),
    /// Write types, clients and other files made from the schema
    Gen {
        /// ts, client, zod, openapi, seed, rust, go, python, kotlin, swift, dart, or a .jinja file
        what: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Write nothing, exit with 3 when the file is out of date
        #[arg(long)]
        check: bool,
        #[arg(long, default_value = "schema.toml")]
        schema: PathBuf,
    },
    /// Serve tools for a coding agent over stdin and stdout
    Mcp,
    #[command(subcommand)]
    Skill(SkillCmd),
}

/// The link of this instance to a panel
#[derive(Subcommand)]
enum PanelCmd {
    /// Print the code by which a panel takes this instance in
    Code {
        #[command(flatten)]
        s: Run,
    },
    /// Forget the panel and everybody who came through it
    Leave {
        #[command(flatten)]
        s: Run,
    },
}
/// Change the schema step by step
#[derive(Subcommand)]
enum MigrationCmd {
    /// Write an empty migration
    New { name: String },
    /// Write what leads from the migrations to schema.toml
    Diff {
        name: String,
        /// Like visits.price=cost or visits=jobs
        #[arg(long)]
        rename: Vec<String>,
    },
    /// Bring here what was applied elsewhere, as in the studio
    Pull {
        /// Write schema.toml from another database instead: a Postgres address or a SQLite file, only read
        #[arg(long, env = "VELESDB_FROM", hide_env_values = true)]
        from: Option<String>,
        /// Taken only to refuse it: clap would repeat an address with its password
        #[arg(hide = true)]
        stray: Option<String>,
    },
    /// Show which migrations the server has
    List,
    /// Try new migrations on a copy of the data: errors, how long writes wait, who loses access
    Check,
    /// Apply new migrations on the server
    Apply {
        /// Why a table or a channel is opened to everybody, when it is
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Write a migration that takes the last one back, on the server
    Undo,
}
/// Changes prepared next to the live schema
#[derive(Subcommand)]
enum ChangesCmd {
    List,
    Open {
        name: String,
    },
    Show {
        name: String,
    },
    /// Put schema.toml into the change
    Push {
        name: String,
    },
    Apply {
        name: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    Discard {
        name: String,
    },
}
/// Access rules
#[derive(Subcommand)]
enum RulesCmd {
    /// Run rules/*.test.toml against schema.toml, no server needed
    Test {
        #[arg(default_value = "rules")]
        dir: PathBuf,
    },
    /// Say which part of a rule refuses
    Explain {
        #[arg(value_parser = ["read", "create", "update", "delete"])]
        action: String,
        table: String,
        id: String,
        /// Id of the person, a visitor without it
        #[arg(long)]
        user: Option<String>,
    },
    /// Print the Postgres policies made from the rules
    Sql,
    /// Try to read and change every table as a visitor, and roll it back
    Probe,
    /// Close a table to everybody right now
    Close {
        table: String,
        #[arg(long)]
        reason: String,
    },
}
/// Encrypted copies of everything
#[derive(Subcommand)]
enum BackupCmd {
    Create,
    List,
    /// Load a backup into a throwaway database
    Check {
        name: String,
    },
    /// Print the recovery key. Without it a backup cannot be opened
    Key,
    /// Restore into a new data folder and an empty database. Reads the recovery key from stdin
    Restore {
        name: String,
        /// Folder with backups
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        db: Option<String>,
        #[arg(long)]
        data: PathBuf,
        /// `velesdb-panel` takes only a backup of a panel.
        #[arg(skip)]
        panel: bool,
    },
}
/// Look into the database
#[derive(Subcommand)]
enum DbCmd {
    /// Copy rows and people of another database into this project, without a server
    Copy {
        /// A Postgres address or a SQLite file, only read
        #[arg(long, env = "VELESDB_FROM", hide_env_values = true)]
        from: Option<String>,
        /// Save the good rows when some are bad
        #[arg(long)]
        skip_bad: bool,
        #[command(flatten)]
        s: Run,
        /// Taken only to refuse it: clap would repeat an address with its password
        #[arg(hide = true)]
        stray: Option<String>,
    },
    /// Run SQL past all rules
    Query {
        sql: String,
        /// Allow changes
        #[arg(long)]
        write: bool,
    },
    /// Fill tables with example rows
    Seed {
        #[arg(long, default_value_t = 20)]
        rows: usize,
    },
    /// Load rows from a CSV or JSON file
    Import {
        table: String,
        file: PathBuf,
        /// Save good rows when some are bad
        #[arg(long)]
        skip_bad: bool,
        /// Change rows with the same value of this unique field, instead of `id`
        #[arg(long)]
        key: Option<String>,
    },
}
/// Server keys
#[derive(Subcommand)]
enum KeyCmd {
    List,
    Create {
        name: String,
        /// Like visits:read, can be repeated
        #[arg(long, required = true)]
        can: Vec<String>,
        #[arg(long)]
        days: Option<i64>,
        /// Address or network it works from, like 10.0.0.0/8, can be repeated
        #[arg(long)]
        from: Vec<String>,
    },
    Revoke {
        id: String,
    },
}
/// Instructions for coding agents
#[derive(Subcommand)]
enum SkillCmd {
    /// Write .agents/skills/velesdb
    Add,
    /// Refresh the part made from the schema
    Update,
}

/// One place for the team to make instances of velesdb and to open them.
#[derive(Parser)]
#[command(name = "velesdb-panel", version, arg_required_else_help = true)]
struct PanelCli {
    #[command(subcommand)]
    cmd: PanelOnly,
}

#[derive(Subcommand)]
enum PanelOnly {
    /// Run the panel
    #[command(mut_arg("data", |a| a.default_value("panel")), mut_arg("listen", |a| a.default_value("127.0.0.1:8091")))]
    Serve {
        #[command(flatten)]
        s: Run,
        /// Where instances may run: docker for Compose on this machine, or names of Uncloud contexts
        #[arg(long, env = "VELESDB_HOSTS", value_delimiter = ',', default_value = "docker")]
        hosts: Vec<crate::panel::Host>,
        /// Address of an instance when nobody types another, like https://{name}.example.com
        #[arg(long, env = "VELESDB_INSTANCES", default_value = "http://localhost:{port}")]
        instances: String,
        /// Image of an instance when nobody types another
        #[arg(long, env = "VELESDB_IMAGE", default_value = concat!("ghcr.io/alex-oleshkevich/velesdb:", env!("CARGO_PKG_VERSION")))]
        image: String,
    },
    /// Make the first owner without the studio. Reads the password from stdin
    #[command(mut_arg("data", |a| a.default_value("panel")))]
    Owner {
        email: String,
        #[command(flatten)]
        s: Run,
    },
    /// Restore the panel from a backup into a new data folder. Reads the recovery key from stdin
    Restore {
        name: String,
        /// Folder with backups
        #[arg(long)]
        from: PathBuf,
        /// Postgres address or a SQLite file, empty
        #[arg(long, env = "VELESDB_DATABASE")]
        db: Option<String>,
        /// New folder of the panel
        #[arg(long, env = "VELESDB_DATA", default_value = "panel")]
        data: PathBuf,
    },
}

/// The files or the schema differ.
const DIFFERENT: u8 = 3;
/// A person has to do something: prove who they are or give a reason.
const PERSON: u8 = 4;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Stop(String, u8);

pub async fn server_main() -> ExitCode {
    finish(run(Cli::parse()).await)
}

pub async fn panel_main() -> ExitCode {
    let done = match PanelCli::parse().cmd {
        PanelOnly::Serve { s, hosts, instances, image } => {
            serve(s, Some(crate::panel::Setup { address: instances, hosts, image })).await
        }
        PanelOnly::Owner { email, s } => owner(&email, &s, false).await.map(|id| println!("{id}")),
        PanelOnly::Restore { name, from, db, data } => {
            backups(BackupCmd::Restore { name, from, db, data, panel: true }, &Output { json: false }, false).await
        }
    };
    finish(done)
}

fn finish(done: Result<()>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(e.downcast_ref::<Stop>().map_or(1, |s| s.1))
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let out = Output { json: cli.json };
    match cli.cmd {
        Cmd::Init => init(),
        Cmd::Dev(s) => serve(Run { test_services: true, ..s }, None).await,
        Cmd::Serve(s) => serve(s, None).await,
        Cmd::Health(s) => {
            let r = reqwest::get(format!("http://127.0.0.1:{}/health", s.listen.port())).await?;
            ensure!(r.status().is_success(), "the server answers {}", r.status());
            Ok(())
        }
        Cmd::Panel(PanelCmd::Code { s }) => {
            let code = crate::panel::code(&*App::open(config(&s, None)).await?).await?;
            out.show(&json!({ "code": code }), || code.clone())
        }
        Cmd::Panel(PanelCmd::Leave { s }) => Ok(crate::panel::leave(&*App::open(config(&s, None)).await?).await?),
        Cmd::Owner { email, s } => {
            let id = owner(&email, &s, cli.no_input).await?;
            out.show(&json!({ "id": id }), || id.clone())
        }
        Cmd::Login { url, email } => login(&url, email, cli.no_input).await,
        Cmd::Logout => {
            if let Ok(s) = Server::saved() {
                let _ = s.call("POST", "/auth/sign-out", Some(json!({}))).await;
                std::fs::remove_file(credentials()?)?;
            }
            Ok(())
        }
        Cmd::Status => status(&out).await,
        Cmd::Migration(c) => migration(c, &out).await,
        Cmd::Changes(c) => changes(c, &out).await,
        Cmd::Rules(c) => rules(c, &out).await,
        Cmd::Backup(c) => backups(c, &out, cli.no_input).await,
        Cmd::Db(c) => database(c, &out).await,
        Cmd::Key(c) => {
            let s = Server::saved()?;
            let v = match c {
                KeyCmd::List => s.call("GET", "/admin/keys", None).await?,
                KeyCmd::Create { name, can, days, from } => {
                    let k = json!({ "name": name, "can": can, "days": days, "nets": from });
                    s.call("POST", "/admin/keys", Some(k)).await?
                }
                KeyCmd::Revoke { id } => s.call("DELETE", &format!("/admin/keys/{id}"), None).await?,
            };
            out.show(&v, || v["key"].as_str().map_or_else(|| table(&v["data"]), str::to_string))
        }
        Cmd::Gen { what, out, check, schema } => generate(&what, out, check, &schema),
        Cmd::Mcp => crate::mcp::serve(Server::saved()?).await,
        Cmd::Skill(_) => skill(),
    }
}

async fn owner(email: &str, s: &Run, no_input: bool) -> Result<String> {
    let app = App::open(config(s, None)).await?;
    ensure!(admin::setup_token(&app).await?.is_some(), "there is an owner already");
    Ok(admin::make_owner(&app, email, secret("Password", no_input)?).await?)
}

struct Output {
    json: bool,
}

impl Output {
    fn show(&self, v: &Value, text: impl FnOnce() -> String) -> Result<()> {
        let s = if self.json { serde_json::to_string_pretty(v)? } else { text() };
        if !s.is_empty() {
            // A closed pipe, as in `| head`, is not an error.
            let _ = writeln!(std::io::stdout(), "{}", s.trim_end());
        }
        Ok(())
    }
}

/// Rows as columns of equal width.
fn table(v: &Value) -> String {
    let rows: Vec<&serde_json::Map<String, Value>> =
        v.as_array().into_iter().flatten().filter_map(Value::as_object).collect();
    let Some(first) = rows.first() else { return String::new() };
    let text = |v: &Value| match v {
        Value::Null => String::new(),
        Value::String(s) => s.lines().next().unwrap_or("").chars().take(60).collect(),
        v => v.to_string().chars().take(60).collect(),
    };
    let names: Vec<&String> = first.keys().collect();
    let cells: Vec<Vec<String>> = std::iter::once(names.iter().map(ToString::to_string).collect())
        .chain(rows.iter().map(|r| names.iter().map(|n| r.get(*n).map(text).unwrap_or_default()).collect()))
        .collect();
    let width: Vec<usize> =
        (0..names.len()).map(|k| cells.iter().map(|r| r[k].chars().count()).max().unwrap_or(0)).collect();
    cells
        .iter()
        .map(|r| {
            r.iter().zip(&width).map(|(c, w)| format!("{c:<w$}")).collect::<Vec<_>>().join("  ").trim_end().to_string()
                + "\n"
        })
        .collect()
}

fn access(r: &Value) -> String {
    let part = |title: &str, l: &Value| match table(l) {
        t if t.is_empty() => t,
        t => format!("{title}\n{t}"),
    };
    part("more access", &r["wider"]) + &part("less access", &r["narrower"])
}

fn ask(what: &str, no_input: bool) -> Result<String> {
    ensure!(!no_input && std::io::stdin().is_terminal(), "{what} is needed, give it as a flag");
    eprint!("{what}: ");
    let mut s = String::new();
    std::io::stdin().lock().read_line(&mut s)?;
    Ok(s.trim().into())
}

/// From stdin when it is a pipe, else typed without showing. Flags would leave it in the shell history.
fn secret(what: &str, no_input: bool) -> Result<String> {
    let typed = std::io::stdin().is_terminal();
    ensure!(!(typed && no_input), "{what} is needed, send it to stdin");
    let echo = |on: &str| {
        if typed {
            let _ = std::process::Command::new("stty").arg(on).status();
        }
    };
    if typed {
        eprint!("{what}: ");
    }
    echo("-echo");
    let mut s = String::new();
    let read = std::io::stdin().lock().read_line(&mut s);
    echo("echo");
    if typed {
        eprintln!();
    }
    read?;
    let s = s.trim_end_matches(['\n', '\r']).to_string();
    ensure!(!s.is_empty(), "{what} is empty");
    Ok(s)
}

fn config(s: &Run, panel: Option<crate::panel::Setup>) -> Config {
    Config {
        database: s.db.clone().unwrap_or_else(|| s.data.join("velesdb.db").to_string_lossy().into_owned()),
        data: s.data.clone(),
        public_url: s
            .url
            .clone()
            .unwrap_or_else(|| format!("http://localhost:{}", s.listen.port()))
            .trim_end_matches('/')
            .into(),
        test_services: s.test_services,
        trust_proxy: s.trust_proxy,
        panel,
    }
}

async fn serve(s: Run, panel: Option<crate::panel::Setup>) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let color = std::io::stderr().is_terminal();
    tracing_subscriber::fmt().with_env_filter(filter).with_ansi(color).with_writer(std::io::stderr).init();
    let listener =
        tokio::net::TcpListener::bind(s.listen).await.with_context(|| format!("cannot listen on {}", s.listen))?;
    let app = App::open(config(&s, panel)).await?;
    backup::clean(&app.config.data);
    if app.panel.is_none() {
        let mut new = false;
        if let Ok(code) = std::env::var("VELESDB_PANEL_CODE") {
            let settings = std::env::var("VELESDB_SETTINGS").ok();
            new = crate::panel::adopt(&app, &code, settings.as_deref()).await?;
        }
        for m in admin::apply_folder(&app, &s.migrations).await? {
            tracing::info!("applied {m}");
        }
        // After the project's own migrations, so its own `tasks` wins.
        if new && std::env::var("VELESDB_EXAMPLE").is_ok_and(|v| v == "true") {
            crate::panel::example(&app).await;
        }
    }
    crate::jobs::start(&app);
    crate::events::start(&app);
    crate::logins::start(&app);
    crate::panel::start(&app).await?;
    tracing::info!("studio: {}/studio", app.config.public_url);
    if let Some(t) = admin::setup_token(&app).await? {
        if color {
            tracing::info!("no owner yet, open {}/studio#setup={t}", app.config.public_url);
        } else {
            // Whoever reads collected logs would become the owner.
            let name = if app.panel.is_some() { "velesdb-panel" } else { "velesdb" };
            tracing::info!("no owner yet, run `{name} owner <email>` with the same flags");
        }
    }
    if app.config.test_services {
        tracing::warn!("test services are on: anybody can sign in under any name");
    }
    let service = crate::http::router(app).into_make_service_with_connect_info::<SocketAddr>();
    let server = axum::serve(listener, service).with_graceful_shutdown(stop());
    tokio::select! {
        r = server => r?,
        // Live updates never end by themselves, so waiting has a limit.
        () = async { stop().await; tokio::time::sleep(std::time::Duration::from_secs(10)).await } => {}
    }
    Ok(())
}

async fn stop() {
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => drop(s.recv().await),
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        () = term => {}
    }
}

fn init() -> Result<()> {
    ensure!(!Path::new("schema.toml").exists(), "schema.toml already exists");
    std::fs::create_dir_all("migrations")?;
    std::fs::create_dir_all("rules")?;
    std::fs::write("schema.toml", Schema::base().to_toml())?;
    let known = std::fs::read_to_string(".gitignore").unwrap_or_default();
    if !known.lines().any(|l| l.trim() == "/data/") {
        std::fs::write(".gitignore", format!("{known}/data/\n"))?;
    }
    eprintln!("made schema.toml, migrations/ and rules/\nnext: velesdb dev");
    Ok(())
}

fn credentials() -> Result<PathBuf> {
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".config")));
    Ok(dir.context("no home folder")?.join("velesdb").join("login.json"))
}

pub struct Server {
    pub url: String,
    token: String,
    http: reqwest::Client,
}

impl Server {
    fn new(url: &str, token: &str) -> Result<Server> {
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(600)).build()?;
        Ok(Server { url: url.trim_end_matches('/').into(), token: token.into(), http })
    }

    pub fn saved() -> Result<Server> {
        if let (Ok(u), Ok(t)) = (std::env::var("VELESDB_SERVER"), std::env::var("VELESDB_TOKEN")) {
            return Server::new(&u, &t);
        }
        let raw =
            std::fs::read(credentials()?).map_err(|_| Stop("sign in first: velesdb login <url>".into(), PERSON))?;
        let v: Value = serde_json::from_slice(&raw)?;
        Server::new(v["url"].as_str().unwrap_or(""), v["token"].as_str().unwrap_or(""))
    }

    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let mut r = self.http.request(method.parse()?, format!("{}{path}", self.url));
        if !self.token.is_empty() {
            r = r.bearer_auth(&self.token).header("x-velesdb-admin", "1");
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        let res = r.send().await.with_context(|| format!("{} does not answer", self.url))?;
        let (status, text) = (res.status(), res.text().await?);
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if status.is_success() {
            return Ok(if v == "" { Value::Null } else { v });
        }
        let e = &v["error"];
        let mut msg = e["message"].as_str().unwrap_or("the server refused").to_string();
        for (k, p) in e["fields"].as_object().into_iter().flatten() {
            msg += &format!("\n  {k} {}", p.as_str().unwrap_or(""));
        }
        let code = match e["code"].as_str() {
            Some("sudo" | "sign_in") => {
                msg += "\nhint: velesdb login";
                PERSON
            }
            Some("reason") => {
                msg += "\nhint: add --reason";
                PERSON
            }
            Some("conflict") => DIFFERENT,
            _ => 1,
        };
        Err(Stop(msg, code).into())
    }
}

async fn login(url: &str, email: Option<String>, no_input: bool) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    ensure!(crate::http::safe_address(url), "the address must start with https://");
    let email = email.map_or_else(|| ask("Email", no_input), Ok)?;
    let password = secret("Password", no_input)?;
    let s = Server::new(url, "")?;
    let mut e = s.call("POST", "/auth/sign-in", Some(json!({ "email": email, "password": password }))).await?;
    if let Some(m) = e["mfa"].as_str() {
        ensure!(
            e["methods"].as_array().is_some_and(|l| l.contains(&"totp".into())),
            "this account needs a passkey, sign in in the studio"
        );
        let code = ask("Code", no_input)?;
        e = s.call("POST", "/auth/mfa", Some(json!({ "mfa": m, "code": code }))).await?;
    }
    let token = e["token"].as_str().context("the server gave no token")?;
    let me = Server::new(url, token)?.call("GET", "/auth/me", None).await?;
    ensure!(!me["admin"].is_null(), "{email} is not in the team of this project");
    let path = credentials()?;
    std::fs::create_dir_all(path.parent().context("a file has a folder")?)?;
    let _ = std::fs::remove_file(&path);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    f.write_all(json!({ "url": s.url, "token": token }).to_string().as_bytes())?;
    eprintln!("signed in to {} as {email}", s.url);
    Ok(())
}

fn read_schema(p: &Path) -> Result<Schema> {
    let s = Schema::from_toml(&std::fs::read_to_string(p).with_context(|| format!("cannot read {}", p.display()))?)?;
    let bad = s.problems();
    ensure!(
        bad.is_empty(),
        "{}",
        bad.iter().map(|p| format!("{}: {}", p.at, p.problem)).collect::<Vec<_>>().join("\n")
    );
    Ok(s)
}

fn local_migrations() -> Result<Vec<(String, Migration)>> {
    let mut files: Vec<PathBuf> = match std::fs::read_dir("migrations") {
        Ok(d) => {
            d.filter_map(|e| Some(e.ok()?.path())).filter(|p| p.extension().is_some_and(|e| e == "toml")).collect()
        }
        Err(_) => vec![],
    };
    files.sort();
    files
        .into_iter()
        .map(|f| {
            let name = f.file_stem().and_then(|s| s.to_str()).context("a bad file name")?.to_string();
            let m = Migration::from_toml(&std::fs::read_to_string(&f)?).with_context(|| f.display().to_string())?;
            Ok((name, m))
        })
        .collect()
}

fn replay() -> Result<Schema> {
    local_migrations()?.iter().try_fold(Schema::base(), |s, (n, m)| m.apply_to(&s).with_context(|| n.clone()))
}

fn write_migration(name: &str, m: &Migration) -> Result<PathBuf> {
    ensure!(
        name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "a name is letters, digits, - and _"
    );
    std::fs::create_dir_all("migrations")?;
    let p = PathBuf::from(format!("migrations/{}.toml", crate::migrate::stamped(name)));
    std::fs::File::create_new(&p)?.write_all(m.to_toml().as_bytes())?;
    Ok(p)
}

async fn new_ones(s: &Server) -> Result<(Vec<(String, Migration)>, Value)> {
    let known = s.call("GET", "/admin/migrations", None).await?;
    let mut out = Vec::new();
    for (n, m) in local_migrations()? {
        match known["data"].as_array().into_iter().flatten().find(|k| k["name"] == n.as_str()) {
            None if m.is_empty() => eprintln!("{n} is empty, skipped"),
            None => out.push((n, m)),
            Some(k) => ensure!(k["hash"] == crypto::sha(m.to_toml()).as_str(), "{n} was changed after it was applied"),
        }
    }
    Ok((out, known))
}

async fn pull(s: &Server) -> Result<Vec<String>> {
    let before = replay().ok();
    let (_, known) = new_ones(s).await?;
    std::fs::create_dir_all("migrations")?;
    let mut got = Vec::new();
    for m in known["data"].as_array().into_iter().flatten().rev() {
        let name = m["name"].as_str().filter(|n| !n.contains(['/', '\\'])).context("a bad name on the server")?;
        let p = PathBuf::from(format!("migrations/{name}.toml"));
        if !p.exists() {
            std::fs::write(&p, m["body"].as_str().context("a migration without a body")?)?;
            got.push(name.to_string());
        }
    }
    let file = Path::new("schema.toml");
    if !file.exists() || before == Some(read_schema(file)?) {
        std::fs::write(file, replay()?.to_toml())?;
    } else {
        eprintln!("schema.toml has changes of its own and stays as it is");
    }
    Ok(got)
}

async fn migration(c: MigrationCmd, out: &Output) -> Result<()> {
    match c {
        MigrationCmd::New { name } => {
            let p = write_migration(&name, &Migration { note: name.clone(), ..Migration::default() })?;
            out.show(&json!({ "file": p }), || p.display().to_string())
        }
        MigrationCmd::Diff { name, rename } => {
            let (mut tables, mut fields) = (vec![], vec![]);
            for r in rename {
                let (from, to) = r.split_once('=').context("a rename is like visits.price=cost")?;
                match from.split_once('.') {
                    Some((t, f)) => fields.push(RenameField { table: t.into(), from: f.into(), to: to.into() }),
                    None => tables.push(Rename { from: from.into(), to: to.into() }),
                }
            }
            let m = Migration::diff(&replay()?, &read_schema(Path::new("schema.toml"))?, tables, fields)?;
            if m.is_empty() {
                eprintln!("nothing changes");
                return Ok(());
            }
            if !m.drop_field.is_empty() && !m.add_field.is_empty() {
                eprintln!("hint: a renamed field looks like a dropped and a new one, give it with --rename");
            }
            let p = write_migration(&name, &m)?;
            out.show(&json!({ "file": p, "risky": m.is_risky() }), || p.display().to_string())
        }
        MigrationCmd::Pull { stray: Some(_), .. } => bail!("give the address of the other database with --from"),
        MigrationCmd::Pull { from: Some(from), .. } => take_schema(&from, out).await,
        MigrationCmd::Pull { from: None, .. } => {
            let got = pull(&Server::saved()?).await?;
            out.show(&json!({ "new": got }), || got.join("\n"))
        }
        MigrationCmd::List => {
            let s = Server::saved()?;
            let (new, known) = new_ones(&s).await?;
            let mut l: Vec<Value> = known["data"]
                .as_array()
                .into_iter()
                .flatten()
                .rev()
                .map(|m| json!({ "name": m["name"], "applied": m["at"], "ms": m["took_ms"] }))
                .collect();
            l.extend(new.iter().map(|(n, _)| json!({ "name": n, "applied": null, "ms": null })));
            let l = Value::Array(l);
            out.show(&l, || table(&l))
        }
        MigrationCmd::Check => {
            let s = Server::saved()?;
            let (new, _) = new_ones(&s).await?;
            // Each next one stands on the ones before it, so on the server only the first can be tried.
            let Some((n, m)) = new.first() else {
                eprintln!("nothing new");
                return Ok(());
            };
            let r = s.call("POST", "/admin/schema/check", Some(json!({ "migration": m.to_toml() }))).await?;
            let wait = match (r["took_ms"].as_i64(), r["unmeasured"].as_str()) {
                (Some(ms), _) => format!("writes wait {ms} ms"),
                (_, Some(why)) => format!("writes wait: not measured, {why}"),
                _ => String::new(),
            };
            out.show(&r, || format!("{n}: {wait}\n{}", access(&r)))?;
            let bad = r["problems"].as_array().is_some_and(|p| !p.is_empty()) || !r["error"].is_null();
            ensure!(!bad, "{n}: {}{}", r["error"].as_str().unwrap_or(""), table(&r["problems"]));
            Ok(())
        }
        MigrationCmd::Apply { reason } => {
            let s = Server::saved()?;
            warn_by_hand(&s).await?;
            for (n, m) in new_ones(&s).await?.0 {
                let b = json!({ "name": n, "migration": m.to_toml(), "reason": reason });
                let r = s.call("POST", "/admin/schema/apply", Some(b)).await?;
                eprintln!("applied {n} in {} ms", r["took_ms"]);
            }
            Ok(())
        }
        MigrationCmd::Undo => {
            let s = Server::saved()?;
            let list = s.call("GET", "/admin/migrations", None).await?;
            let last = list["data"][0]["name"].as_str().context("nothing to undo")?;
            let r = s.call("POST", "/admin/migrations/undo", Some(json!({ "name": last }))).await?;
            let name = r["name"].as_str().context("the server gave no name")?;
            // Without it the folder still thinks the undone step is there.
            if Path::new("migrations").is_dir() {
                pull(&s).await?;
            }
            out.show(&r, || name.into())
        }
    }
}

/// Starts schema.toml from another database. A schema somebody has worked on stays as it is.
async fn take_schema(from: &str, out: &Output) -> Result<()> {
    let file = Path::new("schema.toml");
    let free = !file.exists() || read_schema(file).is_ok_and(|s| s == Schema::base());
    ensure!(free, "schema.toml already describes tables, move it away first");
    let crate::introspect::Made { schema, notes, review, .. } = crate::introspect::read(from).await?;
    let left = Path::new("review.sql");
    ensure!(review.is_empty() || !left.exists(), "review.sql is there already, move it away first");
    let head: String = notes.iter().map(|n| format!("# {n}\n")).collect();
    let head = if head.is_empty() { head } else { format!("# Not carried over as it was:\n{head}\n") };
    std::fs::write(file, head + &schema.to_toml())?;
    if !review.is_empty() {
        std::fs::write(left, &review)?;
    }
    for n in &notes {
        eprintln!("{n}");
    }
    let tables = schema.tables.len();
    let closed = schema.tables.values().filter(|t| t.rules.is_empty()).count();
    let review = (!review.is_empty()).then_some("review.sql");
    out.show(&json!({ "file": "schema.toml", "tables": tables, "notes": notes, "review": review }), || {
        let next = "next: velesdb migration diff start, then velesdb db copy for the rows and the people";
        format!("schema.toml: {tables} tables, {closed} closed until they have rules\n{next}")
    })
}

/// A server older than this program does not know the question. Any other failure is not an answer of "nothing".
async fn by_hand(s: &Server) -> Result<Vec<String>> {
    let v = match s.call("GET", "/admin/drift", None).await {
        Err(e) if e.downcast_ref::<Stop>().is_some_and(|s| s.0 == "not found") => Value::Null,
        v => v?,
    };
    Ok(v["data"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str().map(String::from)).collect())
}

/// Said before an apply, which goes on: the change by hand stays until it is recorded or reverted.
async fn warn_by_hand(s: &Server) -> Result<()> {
    for c in by_hand(s).await? {
        eprintln!("changed outside migrations: {c} (record or revert it in the studio, under Changes)");
    }
    Ok(())
}

async fn status(out: &Output) -> Result<()> {
    let s = Server::saved()?;
    let v = s.call("GET", "/admin/overview", None).await?;
    let (new, _) = new_ones(&s).await?;
    let main = s.call("GET", "/admin/schema", None).await?;
    let by_hand = by_hand(&s).await?;
    let here = Path::new("schema.toml").exists().then(|| read_schema(Path::new("schema.toml"))).transpose()?;
    let there = Schema::from_toml(main["toml"].as_str().unwrap_or(""))?;
    let word = if here.is_none() { "no schema.toml here" } else { "same" };
    let same = here.is_none_or(|h| h == there);
    let r = json!({ "server": s.url, "name": v["name"], "version": v["version"], "database": v["database"], "schema_same": same, "new_migrations": new.len(), "changed_by_hand": by_hand });
    out.show(&r, || {
        format!(
            "{}  {} {}  {}\nschema: {}\nnew migrations: {}",
            s.url,
            v["name"].as_str().unwrap_or(""),
            v["version"].as_str().unwrap_or(""),
            v["database"].as_str().unwrap_or(""),
            if same { word } else { "differs" },
            new.len()
        ) + &by_hand.iter().map(|c| format!("\nchanged outside migrations: {c}")).collect::<String>()
    })?;
    if !by_hand.is_empty() {
        Err(Stop("the database was changed outside migrations".into(), DIFFERENT).into())
    } else if same && new.is_empty() {
        Ok(())
    } else {
        Err(Stop("the server and this folder differ".into(), DIFFERENT).into())
    }
}

async fn changes(c: ChangesCmd, out: &Output) -> Result<()> {
    let s = Server::saved()?;
    let at = |n: &str| format!("/admin/changes/{n}");
    let v = match c {
        ChangesCmd::List => {
            let v = s.call("GET", "/admin/changes", None).await?;
            return out.show(&v["data"], || table(&v["data"]));
        }
        ChangesCmd::Open { name } => s.call("POST", "/admin/changes", Some(json!({ "name": name }))).await?,
        ChangesCmd::Show { name } => s.call("GET", &at(&name), None).await?,
        ChangesCmd::Push { name } => {
            let t = read_schema(Path::new("schema.toml"))?.to_toml();
            s.call("PUT", &at(&name), Some(json!({ "toml": t }))).await?
        }
        ChangesCmd::Apply { name, reason } => {
            warn_by_hand(&s).await?;
            s.call("POST", &format!("{}/apply", at(&name)), Some(json!({ "reason": reason }))).await?
        }
        ChangesCmd::Discard { name } => s.call("DELETE", &at(&name), None).await?,
    };
    out.show(&v, || {
        let clash: Vec<&str> = v["conflicts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let clash = if clash.is_empty() { String::new() } else { format!("conflicts: {}\n", clash.join(", ")) };
        format!("{clash}{}{}", v["migration"].as_str().or(v["name"].as_str()).unwrap_or(""), access(&v))
    })
}

/// Tests of rules in a throwaway database made from schema.toml.
pub async fn test_rules(schema: &Schema, dir: &Path) -> Result<Vec<Value>> {
    let tmp = std::env::temp_dir().join(format!("velesdb-{}", crypto::hex(&crypto::random::<8>())));
    std::fs::create_dir_all(&tmp)?;
    let done = async {
        let db = crate::db::Db::open(tmp.join("t.db").to_str().context("the path is not text")?, &[0; 32]).await?;
        let base = crate::migrate::prepare(&db).await?;
        let m = Migration::diff(&base, schema, vec![], vec![])?;
        crate::migrate::run(&db, &base, "test", &m).await?;
        let scope =
            crate::records::Scope { schema, db: &db, person: None, staff: false, me: None, veil: false, can: None };
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("no folder {}", dir.display()))?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.to_string_lossy().ends_with(".test.toml"))
            .collect();
        files.sort();
        let mut all = Vec::new();
        for f in files {
            let suite: access::Suite =
                toml::from_str(&std::fs::read_to_string(&f)?).with_context(|| f.display().to_string())?;
            for mut t in access::run_tests(&scope, &suite).await.map_err(|e| anyhow!("{}: {e}", f.display()))? {
                t["file"] = f.display().to_string().into();
                all.push(t);
            }
        }
        anyhow::Ok(all)
    }
    .await;
    std::fs::remove_dir_all(&tmp)?;
    done
}

async fn rules(c: RulesCmd, out: &Output) -> Result<()> {
    match c {
        RulesCmd::Test { dir } => {
            let r = test_rules(&read_schema(Path::new("schema.toml"))?, &dir).await?;
            let bad = r.iter().filter(|t| t["ok"] != true).count();
            out.show(&json!(r), || {
                r.iter()
                    .map(|t| {
                        let word = if t["ok"] == true { "ok  " } else { "FAIL" };
                        let got = if t["ok"] == true {
                            ""
                        } else if t["allowed"] == true {
                            ": was allowed"
                        } else {
                            ": was refused"
                        };
                        format!("{word} {}{got}\n", t["name"].as_str().unwrap_or(""))
                    })
                    .collect()
            })?;
            ensure!(bad == 0, "{bad} of {} tests failed", r.len());
            eprintln!("{} tests passed", r.len());
            Ok(())
        }
        RulesCmd::Explain { action, table, id, user } => {
            let b = json!({ "do": action, "table": table, "id": id, "user": user });
            let v = Server::saved()?.call("POST", "/admin/rules/explain", Some(b)).await?;
            fn tree(v: &Value, deep: usize) -> String {
                let word = match &v["value"] {
                    Value::Bool(true) => "yes",
                    Value::Bool(false) => "no",
                    _ => "unknown",
                };
                let own = format!("{:<8}{}{}\n", word, "  ".repeat(deep), v["rule"].as_str().unwrap_or("no rule"));
                v["parts"].as_array().into_iter().flatten().fold(own, |s, p| s + &tree(p, deep + 1))
            }
            out.show(&v, || tree(&v, 0))
        }
        RulesCmd::Probe => {
            let v = Server::saved()?.call("POST", "/admin/access/probe", Some(json!({}))).await?;
            out.show(&v, || table(&v["data"]))
        }
        RulesCmd::Close { table, reason } => {
            let b = json!({ "table": table, "reason": reason });
            let v = Server::saved()?.call("POST", "/admin/access/close", Some(b)).await?;
            out.show(&v, || format!("closed {table}"))
        }
        RulesCmd::Sql => {
            let sql = crate::ddl::policies(&read_schema(Path::new("schema.toml"))?, "app")?;
            out.show(&json!({ "sql": sql }), || sql.clone())
        }
    }
}

async fn backups(c: BackupCmd, out: &Output, no_input: bool) -> Result<()> {
    if let BackupCmd::Restore { name, from, db, data, panel } = c {
        let key = backup::key_from_text(&secret("Recovery key", no_input)?)?;
        let db = db.unwrap_or_else(|| data.join("velesdb.db").to_string_lossy().into_owned());
        let store = Disk(from);
        if panel && !backup::manifest(&store, &name, &key).await?.of_a_panel() {
            bail!("{name} is the backup of an instance, restore it with velesdb");
        }
        let m = backup::restore(&store, &name, &key, &db, &data).await?;
        let r = json!({ "at": m.at, "rows": m.rows, "files": m.blobs.len() });
        return out.show(&r, || m.rows.iter().filter(|r| *r.1 > 0).map(|(t, n)| format!("{t} {n}\n")).collect());
    }
    let s = Server::saved()?;
    let v = match c {
        BackupCmd::Create => s.call("POST", "/admin/backups", Some(json!({}))).await?,
        BackupCmd::List => s.call("GET", "/admin/backups", None).await?["data"].clone(),
        BackupCmd::Check { name } => {
            let name = if name == "latest" {
                let l = s.call("GET", "/admin/backups", None).await?;
                l["data"][0]["name"].as_str().context("no backups yet")?.to_string()
            } else {
                name
            };
            s.call("POST", &format!("/admin/backups/{name}/check"), Some(json!({}))).await?
        }
        BackupCmd::Key => s.call("GET", "/admin/backups/key", None).await?,
        BackupCmd::Restore { .. } => bail!("handled above"),
    };
    out.show(&v, || match (&v["name"], &v["key"], &v["rows"]) {
        (Value::String(s), ..) | (_, Value::String(s), _) => s.clone(),
        (_, _, Value::Object(r)) => r.iter().filter(|r| *r.1 != 0).map(|(t, n)| format!("{t} {n}\n")).collect(),
        _ => table(&v),
    })
}

/// Rows of a CSV with quotes, `""` inside them and line breaks in cells.
fn csv(src: &str, separator: char) -> Result<Vec<Vec<String>>> {
    let (mut rows, mut row, mut cell, mut quoted) = (Vec::new(), Vec::new(), String::new(), false);
    let mut it = src.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                cell.push('"');
                it.next();
            }
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            c if c == separator && !quoted => row.push(std::mem::take(&mut cell)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut cell).trim_end_matches('\r').to_string());
                rows.push(std::mem::take(&mut row));
            }
            c => cell.push(c),
        }
    }
    ensure!(!quoted, "the file has a quote that never closes");
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell);
        rows.push(row);
    }
    rows.retain(|r| r.len() > 1 || !r[0].is_empty());
    Ok(rows)
}

/// Excel in most of Europe writes `;` between cells and a comma in numbers.
fn separator(src: &str) -> char {
    let head = src.lines().next().unwrap_or("");
    let count = |c: char| head.split('"').step_by(2).map(|p| p.matches(c).count()).sum::<usize>();
    [';', '\t', ','].into_iter().max_by_key(|c| count(*c)).unwrap_or(',')
}

/// Takes away one `'` before a formula at the start and after `;`, a tab or a new line.
fn unmarked(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut starts = true;
    for (k, c) in s.char_indices() {
        let mark = c == '\'' && starts && s[k..].trim_start_matches('\'').starts_with(['=', '+', '-', '@']);
        if !mark {
            out.push(c);
        }
        starts = matches!(c, ';' | '\t' | '\r' | '\n') || (starts && c == '"');
    }
    out
}

fn typed(kind: Option<crate::schema::Kind>, s: &str, comma: bool) -> Value {
    use crate::schema::Kind;
    // The export of the studio marks texts that a spreadsheet would run.
    let s: &str = &unmarked(s);
    let numeric = matches!(kind, Some(Kind::Int | Kind::Float | Kind::Decimal));
    let number = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || "-., ".contains(c));
    let plain = s.replace(['.', ' '], "").replace(',', ".");
    let s = if comma && numeric && s.contains(',') && number(s) { &plain } else { s };
    match kind {
        _ if s.is_empty() => Value::Null,
        Some(Kind::Point) if !s.starts_with(['[', '{']) => {
            let pair: Vec<f64> = s.split(',').filter_map(|p| p.trim().parse().ok()).collect();
            if let [lat, lon] = pair[..] { json!([lon, lat]) } else { s.into() }
        }
        Some(Kind::Choices | Kind::Files) if !s.starts_with('[') => {
            s.split([',', ';']).map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().into()
        }
        Some(Kind::Bool) => serde_json::from_str(&s.to_lowercase()).unwrap_or_else(|_| s.into()),
        Some(Kind::Int | Kind::Float | Kind::Json | Kind::Choices | Kind::Files | Kind::Point | Kind::Vector) => {
            serde_json::from_str(s).unwrap_or_else(|_| s.into())
        }
        _ => s.into(),
    }
}

async fn copy(from: &str, skip_bad: bool, s: &Run, out: &Output) -> Result<()> {
    let app = App::open(config(s, None)).await?;
    let done = crate::transfer::copy(&app, from, skip_bad).await?;
    for line in done.notes.iter().chain(&done.errors) {
        eprintln!("{line}");
    }
    let v = json!({ "saved": done.saved, "there": done.there, "notes": done.notes, "bad": done.errors });
    out.show(&v, || {
        let mut lines: Vec<String> = done.saved.iter().map(|(t, n)| format!("{t}: {n} rows")).collect();
        if done.there > 0 {
            lines.push(format!("{} rows were here already", done.there));
        }
        lines.join("\n")
    })
}

async fn database(c: DbCmd, out: &Output) -> Result<()> {
    if let DbCmd::Copy { from, skip_bad, s, stray } = &c {
        ensure!(stray.is_none(), "give the address of the other database with --from");
        let from = from.as_deref().context("say which database with --from")?;
        return copy(from, *skip_bad, s, out).await;
    }
    let s = Server::saved()?;
    match c {
        DbCmd::Copy { .. } => unreachable!("done above"),
        DbCmd::Query { sql, write } => {
            let v = s.call("POST", "/admin/sql", Some(json!({ "sql": sql, "write": write }))).await?;
            let names: Vec<&str> = v["columns"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let rows = v["rows"].as_array().into_iter().flatten().map(|r| {
                let cells = r.as_array().cloned().unwrap_or_default();
                Value::Object(names.iter().map(ToString::to_string).zip(cells).collect())
            });
            let rows = Value::Array(rows.collect());
            out.show(&rows, || table(&rows))
        }
        DbCmd::Seed { rows } => {
            let v = s.call("GET", "/admin/schema", None).await?;
            let schema = Schema::from_toml(v["toml"].as_str().unwrap_or(""))?;
            let mut by: indexmap::IndexMap<String, Vec<Value>> = indexmap::IndexMap::new();
            for (t, r) in codegen::seed(&schema, rows) {
                by.entry(t).or_default().push(r.into());
            }
            let mut done = Vec::new();
            for (t, r) in by {
                done.push(import(&s, &t, r, false, None).await?);
            }
            out.show(&done.into(), String::new)
        }
        DbCmd::Import { table: t, file, skip_bad, key } => {
            let src = std::fs::read_to_string(&file).with_context(|| format!("cannot read {}", file.display()))?;
            let rows: Vec<Value> = if file.extension().is_some_and(|e| e == "json") {
                serde_json::from_str(&src)?
            } else {
                let v = s.call("GET", "/admin/schema", None).await?;
                let schema = Schema::from_toml(v["toml"].as_str().unwrap_or(""))?;
                let table = schema.tables.get(&t).with_context(|| format!("no table {t}"))?;
                let separator = separator(&src);
                let mut rows = csv(&src, separator)?.into_iter();
                let names = rows.next().context("the file is empty")?;
                rows.map(|r| {
                    Value::Object(
                        names
                            .iter()
                            .zip(r)
                            .map(|(n, c)| (n.clone(), typed(table.field(n).map(|f| f.kind), &c, separator != ',')))
                            .collect(),
                    )
                })
                .collect()
            };
            let done = import(&s, &t, rows, skip_bad, key.as_deref()).await?;
            out.show(&done, String::new)
        }
    }
}

async fn import(s: &Server, t: &str, rows: Vec<Value>, skip_bad: bool, key: Option<&str>) -> Result<Value> {
    let mut saved = 0;
    // All rows are tried before the first is saved: a file is not left half in the table.
    let passes: &[bool] = if skip_bad { &[false] } else { &[true, false] };
    for &check in passes {
        let mut good = true;
        for (k, part) in rows.chunks(500).enumerate() {
            let b = json!({ "rows": part, "skip_bad": skip_bad, "check": check, "key": key });
            let v = s.call("POST", &format!("/admin/import/{t}"), Some(b)).await.inspect_err(|_| {
                if saved > 0 {
                    eprintln!("{t}: {saved} of {} rows are already saved", rows.len());
                }
            })?;
            saved += v["saved"].as_i64().unwrap_or(0);
            for e in v["errors"].as_array().into_iter().flatten() {
                good = false;
                let row = k as i64 * 500 + e["row"].as_i64().unwrap_or(0);
                eprintln!("row {row}: {} {}", e["message"].as_str().unwrap_or(""), e["fields"]);
            }
            // The try does not see a value that repeats in another part of the file.
            ensure!(check || skip_bad || good, "{t}: only the first {saved} of {} rows are saved", rows.len());
        }
        ensure!(!check || good, "{t}: nothing is saved");
    }
    eprintln!("{t}: {saved} of {} rows", rows.len());
    Ok(json!({ "table": t, "saved": saved, "bad": rows.len() as i64 - saved }))
}

fn generate(what: &str, out: Option<PathBuf>, check: bool, schema: &Path) -> Result<()> {
    let s = read_schema(schema)?;
    let text = if what.ends_with(".jinja") {
        codegen::from_template(&s, &std::fs::read_to_string(what)?)?
    } else {
        codegen::by_name(&s, what, "API", "http://localhost:8090").with_context(|| format!("cannot make {what}"))?
    };
    match out {
        None => {
            ensure!(!check, "--check needs --out");
            let _ = std::io::stdout().write_all(text.as_bytes());
        }
        Some(p) if check => {
            if std::fs::read_to_string(&p).unwrap_or_default() != text {
                return Err(Stop(format!("{} is out of date", p.display()), DIFFERENT).into());
            }
        }
        Some(p) => {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::write(&p, text)?;
            eprintln!("wrote {}", p.display());
        }
    }
    Ok(())
}

pub const SKILL: [(&str, &str); 6] = [
    ("SKILL.md", include_str!("../skill/SKILL.md")),
    ("references/rules.md", include_str!("../skill/references/rules.md")),
    ("references/migrations.md", include_str!("../skill/references/migrations.md")),
    ("references/api.md", include_str!("../skill/references/api.md")),
    ("references/views.md", include_str!("../skill/references/views.md")),
    ("references/functions.md", include_str!("../skill/references/functions.md")),
];

fn skill() -> Result<()> {
    let dir = Path::new(".agents/skills/velesdb");
    std::fs::create_dir_all(dir.join("references"))?;
    for (n, text) in SKILL {
        std::fs::write(dir.join(n), text)?;
    }
    if let Ok(s) = read_schema(Path::new("schema.toml")) {
        std::fs::write(
            dir.join("references/schema.md"),
            format!("# Schema of this project\n\n```toml\n{}```\n", s.to_toml()),
        )?;
    }
    eprintln!("wrote {}", dir.display());
    Ok(())
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn csv_with_quotes_and_breaks() {
        let r = csv("\u{feff}a,b\r\n\"x, \"\"y\"\"\",\"1\n2\"\r\n,z", ',').unwrap();
        assert_eq!(r, [vec!["a", "b"], vec!["x, \"y\"", "1\n2"], vec!["", "z"]]);
        let e = csv("title\n\"first\nsecond", ',').unwrap_err();
        assert_eq!(e.to_string(), "the file has a quote that never closes");
    }

    #[test]
    fn a_file_of_a_european_excel() {
        use crate::schema::Kind;
        let src = "name;\"a,b,c\";price\nx;;1.234,50\n";
        assert_eq!((separator(src), separator("a,b\n1;2;3"), separator("one")), (';', ',', ','));
        let cell = |k, s| typed(Some(k), s, true);
        assert_eq!(cell(Kind::Decimal, "1.234,50"), json!("1234.50"));
        assert_eq!(cell(Kind::Float, "-0,5"), json!(-0.5));
        assert_eq!(cell(Kind::Int, "12"), json!(12));
        assert_eq!(cell(Kind::Point, "52.5, 13.4"), json!([13.4, 52.5]));
        assert_eq!(cell(Kind::Choices, "a; b"), json!(["a", "b"]));
        assert_eq!(cell(Kind::Bool, "TRUE"), json!(true));
        assert_eq!(cell(Kind::Text, "'=1+1"), json!("=1+1"));
        assert_eq!(cell(Kind::Text, "a;'=1;\"''-b\n'+c it's"), json!("a;=1;\"'-b\n+c it's"));
    }

    #[test]
    fn commands_are_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        PanelCli::command().debug_assert();
    }
}
