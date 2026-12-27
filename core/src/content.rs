// Copyright the latchat contributors
// SPDX-License-Identifier: AGPL-3.0-only

use serde::{Deserialize, Serialize};

pub const MAX_FILE_SIZE: usize = 1024 * 1024;
pub const MAX_TEXT_SIZE: usize = 64 * 1024;
pub const MAX_NAME_LENGTH: usize = 64;
pub const MAX_ENTRIES: usize = 200;
pub const MIN_POLL_OPTIONS: usize = 2;
pub const MAX_POLL_OPTIONS: usize = 10;
pub const FRAGMENT_SIZE: usize = 3600;
// The first messages of a session also carry a large post-quantum handshake.
pub const HANDSHAKE_FRAGMENT_SIZE: usize = 1900;
pub const MAX_FRAGMENTS: usize =
    (MAX_FILE_SIZE + MAX_FILE_SIZE / 8) / HANDSHAKE_FRAGMENT_SIZE + 10;

pub type Identifier = [u8; 16];

pub type Fingerprint = [u8; 32];

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Target {
    pub author: Vec<u8>,
    pub message: Identifier,
    // The author could show everybody another message under the same identifier.
    pub fingerprint: Fingerprint,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Fragment {
    pub message: Identifier,
    pub position: u16,
    pub total: u16,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Message {
    pub sent_at: i64,
    pub sequence: i64,
    pub content: Content,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Standing {
    pub is_primary: bool,
    pub endorsement: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Content {
    Hello {
        name: String,
        secret: [u8; 32],
        server: String,
        standing: Standing,
    },
    Renew {
        secret: [u8; 32],
    },
    Receipt {
        hashes: Vec<Identifier>,
        is_shown: bool,
    },
    Text {
        conversation: Option<Identifier>,
        text: String,
        file: Option<File>,
        poll: Option<Poll>,
        // Without the quoted text, because a sender could change it.
        reply_to: Option<Target>,
        is_forwarded: bool,
        timer: u32,
    },
    Response {
        conversation: Option<Identifier>,
        target: Target,
        answer: Answer,
    },
    Edit {
        conversation: Option<Identifier>,
        message: Identifier,
        version: u32,
        text: String,
    },
    Delete {
        conversation: Option<Identifier>,
        author: Vec<u8>,
        message: Identifier,
    },
    Read {
        conversation: Option<Identifier>,
        messages: Vec<Identifier>,
    },
    Timer {
        conversation: Option<Identifier>,
        seconds: u32,
    },
    Moved {
        server: String,
    },
    Group {
        group: Identifier,
        name: String,
        timer: u32,
        members: Vec<Member>,
    },
    GroupNumber {
        group: Identifier,
        number: String,
    },
    LeaveGroup {
        group: Identifier,
    },
    Introduction {
        group: Identifier,
        to: Vec<u8>,
        secret: [u8; 32],
        server: String,
    },
    Introduced {
        group: Identifier,
        from: Vec<u8>,
        secret: [u8; 32],
        server: String,
    },
    Account {
        name: String,
        standing: Standing,
    },
    JoinDevice(Introduction),
    InviteContact {
        conversation: Option<SharedConversation>,
        contact: Introduction,
    },
    RemoveDevice {
        identity: Vec<u8>,
    },
    Call(CallOffer),
    CallAnswered {
        call: Identifier,
    },
    EndCall {
        call: Identifier,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Introduction {
    pub name: String,
    pub identity: Vec<u8>,
    pub secret: [u8; 32],
    pub server: String,
    pub standing: Standing,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SharedConversation {
    pub identifier: Identifier,
    pub name: String,
    pub is_hidden: bool,
    pub timer: u32,
}

impl SharedConversation {
    pub fn new(name: &str) -> Self {
        Self {
            identifier: rand::random(),
            name: name.to_owned(),
            is_hidden: false,
            timer: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct File {
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Poll {
    pub options: Vec<String>,
    pub allows_several: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Answer {
    Reaction(Option<String>),
    Votes(Vec<u32>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Member {
    pub identity: Vec<u8>,
    pub person: Identifier,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CallOffer {
    pub call: Identifier,
    pub onion: String,
    pub certificate: Vec<u8>,
    pub token: [u8; 32],
    pub video: bool,
}
