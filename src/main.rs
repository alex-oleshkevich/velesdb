mod access;
mod admin;
mod app;
mod auth;
mod backup;
mod cli;
mod codegen;
mod crypto;
mod db;
mod ddl;
mod error;
mod events;
mod expr;
mod files;
mod functions;
mod geo;
mod hooks;
mod http;
mod jobs;
mod live;
mod mail;
mod mcp;
mod migrate;
mod panel;
mod passkey;
mod privacy;
mod records;
mod schema;
mod services;
mod sql;
mod studio;
mod track;
mod value;

#[cfg(test)]
mod tests;

#[tokio::main]
async fn main() -> std::process::ExitCode {
    cli::main().await
}
