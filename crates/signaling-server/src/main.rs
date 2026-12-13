use remote_common::signaling::{DEFAULT_ADDRESS, PATH};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(DEFAULT_ADDRESS).await?;
    println!("Signaling on ws://{DEFAULT_ADDRESS}{PATH}");
    axum::serve(listener, signaling_server::router()).await
}
