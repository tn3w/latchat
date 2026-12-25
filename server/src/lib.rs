mod store;

use std::io::{Error, ErrorKind, Result};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use latchat_wire::{
    MAX_ACKNOWLEDGED, MAX_KEYS, Request, Response, read_frame, write_frame,
};
use store::{Delivered, Store};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::time::{interval, sleep, timeout};

const MAX_BLOBS: usize = 120_000;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

pub struct Mailboxes {
    store: Mutex<Store>,
    instance: u64,
}

impl Mailboxes {
    pub fn new(max_blobs: usize) -> Self {
        Self {
            store: Mutex::new(Store::new(max_blobs)),
            instance: rand::random(),
        }
    }

    pub async fn handle(
        &self,
        mut stream: impl AsyncRead + AsyncWrite + Unpin,
    ) -> Result<()> {
        let mut delivered = Delivered::new();
        loop {
            let request = timeout(IDLE_TIMEOUT, read_frame(&mut stream)).await??;
            let outcome = match request {
                Request::Put { address, blob } => {
                    self.store().put(address, blob, Instant::now())
                }
                Request::Take { keys, acknowledged }
                    if keys.len() <= MAX_KEYS
                        && acknowledged.len() <= MAX_ACKNOWLEDGED =>
                {
                    self.store().take(&keys, &acknowledged, &mut delivered)
                }
                Request::Take { .. } => return Err(Error::from(ErrorKind::InvalidInput)),
            };

            let response = Response {
                instance: self.instance,
                outcome,
            };
            timeout(WRITE_TIMEOUT, write_frame(&mut stream, &response)).await??;
        }
    }

    pub fn remove_expired(&self) {
        self.store().remove_expired(Instant::now());
    }

    fn store(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .expect("no code panics while it holds the store")
    }
}

pub async fn serve(listener: TcpListener) {
    let mailboxes = Arc::new(Mailboxes::new(MAX_BLOBS));
    tokio::spawn(remove_expired(mailboxes.clone()));

    loop {
        let Ok((stream, _)) = listener.accept().await else {
            sleep(Duration::from_millis(100)).await;
            continue;
        };
        let mailboxes = mailboxes.clone();
        tokio::spawn(async move {
            stream.set_nodelay(true)?;
            mailboxes.handle(stream).await
        });
    }
}

async fn remove_expired(mailboxes: Arc<Mailboxes>) {
    let mut minutes = interval(Duration::from_secs(60));
    loop {
        minutes.tick().await;
        mailboxes.remove_expired();
    }
}
