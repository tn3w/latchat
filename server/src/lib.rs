mod store;

use std::io::{Error, ErrorKind, Result};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use latchat_wire::{
    MAX_ACKNOWLEDGED, MAX_KEYS, Request, Response, read_frame, write_frame,
};
use store::{Delivered, Store};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{interval, sleep, timeout};

const IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

pub async fn serve(listener: TcpListener) {
    let store = Arc::new(Mutex::new(Store::default()));
    let instance = rand::random();
    tokio::spawn(remove_expired(store.clone()));

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            sleep(Duration::from_millis(100)).await;
            continue;
        };
        tokio::spawn(handle(stream, store.clone(), instance));
    }
}

async fn handle(
    mut stream: TcpStream,
    store: Arc<Mutex<Store>>,
    instance: u64,
) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut delivered = Delivered::new();

    loop {
        let request = timeout(IDLE_TIMEOUT, read_frame(&mut stream)).await??;
        let outcome = match request {
            Request::Put { address, blob } => {
                store.lock().unwrap().put(address, blob, Instant::now())
            }
            Request::Take { keys, acknowledged }
                if keys.len() <= MAX_KEYS && acknowledged.len() <= MAX_ACKNOWLEDGED =>
            {
                store
                    .lock()
                    .unwrap()
                    .take(&keys, &acknowledged, &mut delivered)
            }
            Request::Take { .. } => return Err(Error::from(ErrorKind::InvalidInput)),
        };

        let response = Response { instance, outcome };
        timeout(WRITE_TIMEOUT, write_frame(&mut stream, &response)).await??;
    }
}

async fn remove_expired(store: Arc<Mutex<Store>>) {
    let mut minutes = interval(Duration::from_secs(60));
    loop {
        minutes.tick().await;
        store.lock().unwrap().remove_expired(Instant::now());
    }
}
