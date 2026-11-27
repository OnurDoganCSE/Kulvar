//! Development helper: runs the auto-strategy finder without the UI.
#[tokio::main]
async fn main() {
    kulvar_lib::probe_cli().await;
}
