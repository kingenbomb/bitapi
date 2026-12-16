#[tokio::main]
async fn main() -> anyhow::Result<()> {
    bit_api::serve(Default::default()).await
}
