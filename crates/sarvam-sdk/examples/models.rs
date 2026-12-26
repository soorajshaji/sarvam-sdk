//! Print the model catalogue from `GET /v2/models`.

use sarvam_sdk::SarvamClient;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = SarvamClient::from_env()?;
    for m in client.list_models().await? {
        let reasoning = match &m.reasoning {
            Some(r) => format!("efforts={:?} can_disable={}", r.efforts, r.can_disable),
            None => "no reasoning control".into(),
        };
        println!(
            "{:<28} {:<28} tools={:<5} ctx={:<8} max_tokens={:<6} {}",
            m.id,
            m.display_name,
            m.supports_tools,
            m.context_length.map(|c| c.to_string()).unwrap_or_default(),
            m.max_tokens_or_default(),
            reasoning
        );
    }
    Ok(())
}
