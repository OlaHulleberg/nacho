use nacho_tui::app;
use nacho_tui::transport::parse_launch_args;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mode = parse_launch_args(std::env::args().skip(1));
    app::run(mode).await
}
