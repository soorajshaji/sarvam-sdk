use clap::Parser;

/// Local mock of Sarvam's /v2 API (models + streaming chat completions).
#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Port to listen on (127.0.0.1 only).
    #[arg(long, default_value_t = 8787)]
    port: u16,
    /// Delay between streamed chunks, in milliseconds.
    #[arg(long, default_value_t = 40)]
    latency_ms: u64,
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let args = Args::parse();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", args.port)).await?;
    println!("sarvam-mock listening on http://{}", listener.local_addr()?);
    println!("  set SARVAM_BASE_URL=http://127.0.0.1:{} and any SARVAM_API_KEY except 'bad'", args.port);
    println!("  magic prompts: !quota (402), !overload (503), !ratelimit (429), !long, 'html', 'use tool <name>'");
    let cfg = sarvam_mock::MockConfig { latency_ms: args.latency_ms };
    axum::serve(listener, sarvam_mock::router(cfg))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}
