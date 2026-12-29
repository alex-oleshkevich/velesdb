#[tokio::main]
async fn main() -> std::process::ExitCode {
    velesdb::server_main().await
}
