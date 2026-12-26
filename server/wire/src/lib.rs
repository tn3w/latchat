// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

pub mod proof;
pub mod tls;

use std::io::{Error, ErrorKind, Result};

use proof::Proof;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const TOR_CELL_SIZE: usize = 498;
pub const TLS_OVERHEAD: usize = 22;
// Fills exactly 8 Tor cells: a few bytes more would cost a ninth.
pub const FRAME_SIZE: usize = 8 * TOR_CELL_SIZE - TLS_OVERHEAD;
pub const BLOB_SIZE: usize = FRAME_SIZE - 96;
pub const MAX_KEYS: usize = 90;
pub const MAX_ACKNOWLEDGED: usize = 100;

pub type ReadKey = [u8; 32];
pub type Address = [u8; 32];

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum Request {
    Put {
        address: Address,
        proof: Proof,
        blob: Vec<u8>,
    },
    Take {
        keys: Vec<ReadKey>,
        acknowledged: Vec<u64>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Response {
    pub instance: u64,
    pub effort: u32,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum Outcome {
    Stored,
    Unpaid,
    Full,
    Empty,
    Blob {
        id: u64,
        address: Address,
        blob: Vec<u8>,
    },
}

pub fn address_of(key: &ReadKey) -> Address {
    Sha256::digest(key).into()
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &impl Serialize,
) -> Result<()> {
    let mut frame = vec![0; FRAME_SIZE];
    postcard::to_slice(message, &mut frame).map_err(invalid)?;
    writer.write_all(&frame).await?;
    writer.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<T> {
    let mut frame = vec![0; FRAME_SIZE];
    reader.read_exact(&mut frame).await?;
    let (message, _padding) = postcard::take_from_bytes(&frame).map_err(invalid)?;
    Ok(message)
}

fn invalid(error: postcard::Error) -> Error {
    Error::new(ErrorKind::InvalidData, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn frame_length(message: &impl Serialize) -> usize {
        let mut frame = Vec::new();
        write_frame(&mut frame, message).await.unwrap();
        frame.len()
    }

    #[tokio::test]
    async fn largest_messages_fill_exactly_one_frame() {
        let put = Request::Put {
            address: [255; 32],
            proof: Proof {
                nonce: u64::MAX,
                solution: [255; 16],
            },
            blob: vec![255; BLOB_SIZE],
        };
        let take = Request::Take {
            keys: vec![[255; 32]; MAX_KEYS],
            acknowledged: vec![u64::MAX; MAX_ACKNOWLEDGED],
        };
        let blob = Response {
            instance: u64::MAX,
            effort: u32::MAX,
            outcome: Outcome::Blob {
                id: u64::MAX,
                address: [255; 32],
                blob: vec![255; BLOB_SIZE],
            },
        };

        assert_eq!(frame_length(&put).await, FRAME_SIZE);
        assert_eq!(frame_length(&take).await, FRAME_SIZE);
        assert_eq!(frame_length(&blob).await, FRAME_SIZE);
    }

    #[tokio::test]
    async fn frames_survive_the_round_trip() {
        let request = Request::Put {
            address: [7; 32],
            proof: Proof::default(),
            blob: vec![1, 2, 3],
        };
        let mut frame = Vec::new();
        write_frame(&mut frame, &request).await.unwrap();

        let decoded: Request = read_frame(&mut frame.as_slice()).await.unwrap();
        assert_eq!(decoded, request);
    }
}
