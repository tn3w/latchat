// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

#![no_main]

use std::io::Cursor;

use latchat_server::Mailboxes;
use latchat_wire::FRAME_SIZE;
use libfuzzer_sys::fuzz_target;
use tokio::io::{join, sink};
use tokio::runtime::Builder;

// Zeros fill up the rest of a frame, so short inputs already contain several requests.
const INPUT_PER_FRAME: usize = 64;
const MAX_BLOBS: usize = 8;

fuzz_target!(|input: &[u8]| {
    let mut frames = Vec::new();
    for part in input.chunks(INPUT_PER_FRAME) {
        frames.extend_from_slice(part);
        frames.resize(frames.len().next_multiple_of(FRAME_SIZE), 0);
    }

    let runtime = Builder::new_current_thread().enable_time().build().unwrap();
    let mailboxes = Mailboxes::new(MAX_BLOBS, 0).unwrap();
    let stream = join(Cursor::new(frames), sink());
    let _ = runtime.block_on(mailboxes.handle(stream, None));
});
