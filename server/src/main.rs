use std::env;

use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let address = env::args().nth(1).unwrap_or("127.0.0.1:8006".into());
    latchat_server::serve(TcpListener::bind(address).await?).await;
    Ok(())
}
