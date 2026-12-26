// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::net::TcpListener;
use std::process::{Child, Command};
use std::time::Duration;

use latchat_wire::proof::Puzzle;
use latchat_wire::{
    BLOB_SIZE, Outcome, Request, Response, address_of, read_frame, tls, write_frame,
};
use tokio::net::TcpStream;
use tokio::time::sleep;

const KEY: [u8; 32] = [1; 32];

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn ask(address: &str, request: impl FnOnce(Puzzle) -> Request) -> Response {
    let mut attempts = 0;
    let stream = loop {
        match TcpStream::connect(address).await {
            Ok(stream) => break stream,
            Err(error) if attempts == 100 => panic!("{error}"),
            Err(_) => attempts += 1,
        }
        sleep(Duration::from_millis(50)).await;
    };
    let mut stream = tls::connect(stream, None).await.unwrap();
    let puzzle = Puzzle {
        challenge: tls::challenge(stream.get_ref().1).unwrap(),
        number: 0,
        effort: 16,
    };
    write_frame(&mut stream, &request(puzzle)).await.unwrap();
    read_frame(&mut stream).await.unwrap()
}

#[tokio::test]
async fn a_new_program_takes_over_the_blobs() {
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = free.local_addr().unwrap().to_string();
    drop(free);
    let program = env!("CARGO_BIN_EXE_latchat-server");
    let mut server = Server(Command::new(program).arg(&address).spawn().unwrap());

    let stored = ask(&address, |puzzle| Request::Put {
        address: address_of(&KEY),
        proof: puzzle.solve(),
        blob: vec![7; BLOB_SIZE],
    })
    .await;
    assert_eq!(stored.outcome, Outcome::Stored);

    let process = server.0.id().to_string();
    // The second time, a program that took over hands over itself.
    for _ in 0..2 {
        let sent = Command::new("kill").args(["-HUP", &process]).status();
        assert!(sent.unwrap().success());
        sleep(Duration::from_millis(500)).await;

        let taken = ask(&address, |_| Request::Take {
            keys: vec![KEY],
            acknowledged: Vec::new(),
        })
        .await;
        assert_eq!(taken.instance, stored.instance);
        assert!(matches!(taken.outcome, Outcome::Blob { blob, .. }
            if blob == vec![7; BLOB_SIZE]));
    }
    assert!(server.0.try_wait().unwrap().is_none());
    let arguments = std::fs::read_to_string(format!("/proc/{process}/cmdline"));
    assert!(arguments.unwrap().contains("--take-over"));
}
