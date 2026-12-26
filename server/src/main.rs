// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use std::env;
use std::fs::File;
use std::io::{BufReader, BufWriter, Error, Result, Seek, Write, stdin, stdout};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::Arc;

use latchat_server::{MAX_BLOBS, Mailboxes, serve};
use rustix::fs::{MemfdFlags, memfd_create};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

const EFFORT: u32 = 16;
const TAKE_OVER: &str = "--take-over";

#[tokio::main]
async fn main() -> Result<()> {
    let mut reload = signal(SignalKind::hangup())?;
    let address = env::args().nth(1).unwrap_or("127.0.0.1:8006".into());
    let (listener, mailboxes) = if env::args().any(|argument| argument == TAKE_OVER) {
        take_over()?
    } else {
        let mailboxes = Mailboxes::new(MAX_BLOBS, EFFORT)?;
        (TcpListener::bind(&address).await?, mailboxes)
    };
    let (listener, mailboxes) = (Arc::new(listener), Arc::new(mailboxes));
    tokio::spawn(serve(listener.clone(), mailboxes.clone()));

    while reload.recv().await.is_some() {
        let error =
            hand_over(&address, &listener, &mailboxes).unwrap_or_else(|error| error);
        eprintln!("the old program keeps running: {error}");
    }
    Ok(())
}

// Becomes the new program. The blobs wait in a file that exists only in memory, and new
// connections in the open listener.
fn hand_over(
    address: &str,
    listener: &TcpListener,
    mailboxes: &Mailboxes,
) -> Result<Error> {
    let mut memory = File::from(memfd_create("latchat", MemfdFlags::CLOEXEC)?);
    let mut writer = BufWriter::new(&memory);
    let _frozen = mailboxes.save(&mut writer)?;
    writer.flush()?;
    drop(writer);
    memory.rewind()?;

    let program = env::args_os().next().unwrap_or_default();
    Ok(Command::new(program)
        .args([address, TAKE_OVER])
        .stdin(memory)
        .stdout(listener.as_fd().try_clone_to_owned()?)
        .exec())
}

fn take_over() -> Result<(TcpListener, Mailboxes)> {
    let listener = std::net::TcpListener::from(stdout().as_fd().try_clone_to_owned()?);
    let memory = File::from(stdin().as_fd().try_clone_to_owned()?);

    let mut mailboxes = Mailboxes::new(MAX_BLOBS, EFFORT)?;
    if let Err(error) = mailboxes.restore(&mut BufReader::new(&memory)) {
        eprintln!("the blobs of the old program are lost: {error}");
        mailboxes = Mailboxes::new(MAX_BLOBS, EFFORT)?;
    }
    // The memory would otherwise stay in use as long as the input is open.
    memory.set_len(0)?;
    Ok((TcpListener::from_std(listener)?, mailboxes))
}
