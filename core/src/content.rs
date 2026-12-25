use serde::{Deserialize, Serialize};

pub const MAX_FILE_SIZE: usize = 1024 * 1024;
pub const MAX_TEXT_SIZE: usize = 64 * 1024;
pub const FRAGMENT_SIZE: usize = 6000;
pub const MAX_FRAGMENTS: usize = MAX_FILE_SIZE / FRAGMENT_SIZE + 10;

pub type Identifier = [u8; 16];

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
    pub content: Content,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum Content {
    Hello {
        name: String,
        secret: [u8; 32],
    },
    Receipt(Vec<Identifier>),
    Text {
        group: Option<Identifier>,
        text: String,
    },
    File {
        group: Option<Identifier>,
        file: File,
    },
    Group {
        group: Identifier,
        name: String,
        members: Vec<Member>,
    },
    LeaveGroup {
        group: Identifier,
    },
    Introduction {
        group: Identifier,
        to: Vec<u8>,
        secret: [u8; 32],
    },
    Introduced {
        group: Identifier,
        from: Vec<u8>,
        secret: [u8; 32],
    },
    Call(CallOffer),
    EndCall {
        call: Identifier,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct File {
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Member {
    pub identity: Vec<u8>,
    pub name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CallOffer {
    pub call: Identifier,
    pub onion: String,
    pub certificate: Vec<u8>,
    pub token: [u8; 32],
    pub video: bool,
}
