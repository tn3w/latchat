CREATE TABLE settings (
    name TEXT PRIMARY KEY,
    value BLOB NOT NULL
);

CREATE TABLE conversations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE contacts (
    id INTEGER PRIMARY KEY REFERENCES conversations ON DELETE CASCADE,
    state TEXT NOT NULL,
    secret BLOB NOT NULL,
    is_inviter INTEGER NOT NULL,
    is_introduced INTEGER NOT NULL,
    is_verified INTEGER NOT NULL DEFAULT 0,
    identity BLOB
);

CREATE TABLE pre_keys (
    kind TEXT NOT NULL,
    id INTEGER NOT NULL,
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    record BLOB NOT NULL,
    PRIMARY KEY (kind, id)
);

CREATE TABLE sessions (
    contact INTEGER PRIMARY KEY REFERENCES contacts ON DELETE CASCADE,
    record BLOB NOT NULL
);

CREATE TABLE groups (
    id INTEGER PRIMARY KEY REFERENCES conversations ON DELETE CASCADE,
    identifier BLOB NOT NULL UNIQUE,
    admin INTEGER REFERENCES contacts
);

CREATE TABLE members (
    group_id INTEGER NOT NULL REFERENCES groups ON DELETE CASCADE,
    identity BLOB NOT NULL,
    name TEXT NOT NULL,
    contact INTEGER REFERENCES contacts ON DELETE SET NULL,
    PRIMARY KEY (group_id, identity)
);

CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    identifier BLOB NOT NULL,
    conversation INTEGER NOT NULL REFERENCES conversations ON DELETE CASCADE,
    sender TEXT,
    text TEXT NOT NULL,
    mime TEXT,
    file BLOB,
    sent_at INTEGER NOT NULL,
    is_read INTEGER NOT NULL,
    UNIQUE (conversation, identifier)
);

CREATE TABLE fragments (
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    message BLOB NOT NULL,
    position INTEGER NOT NULL,
    bytes BLOB NOT NULL,
    received_at INTEGER NOT NULL,
    PRIMARY KEY (contact, message, position)
);

CREATE TABLE outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    message BLOB,
    secret BLOB NOT NULL,
    blob BLOB NOT NULL,
    hash BLOB NOT NULL,
    is_receipt INTEGER NOT NULL,
    instance INTEGER,
    stored_at INTEGER
);

CREATE INDEX outbox_message ON outbox (message);

CREATE TABLE receipts (
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    hash BLOB NOT NULL,
    PRIMARY KEY (contact, hash)
);
