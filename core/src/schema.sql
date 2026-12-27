-- Copyright the latchat contributors
-- SPDX-License-Identifier: AGPL-3.0-only

CREATE TABLE settings (
    name TEXT PRIMARY KEY,
    value BLOB NOT NULL
);

CREATE TABLE mailboxes (
    address TEXT PRIMARY KEY,
    seed BLOB,
    is_active INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE conversations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    identifier BLOB NOT NULL UNIQUE,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    is_hidden INTEGER NOT NULL,
    is_verified INTEGER NOT NULL DEFAULT 0,
    is_muted INTEGER NOT NULL DEFAULT 0,
    is_pinned INTEGER NOT NULL DEFAULT 0,
    draft TEXT NOT NULL DEFAULT '',
    timer INTEGER NOT NULL DEFAULT 0
);

-- One sequence for all contacts would tell each how much is written to the others.
CREATE TABLE contacts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation INTEGER REFERENCES conversations ON DELETE CASCADE,
    name TEXT NOT NULL,
    state TEXT NOT NULL,
    secret BLOB NOT NULL,
    old_secret BLOB,
    renewed_at INTEGER NOT NULL,
    is_inviter INTEGER NOT NULL,
    is_synced INTEGER NOT NULL,
    is_primary INTEGER NOT NULL,
    identity BLOB,
    endorsement BLOB,
    reads_at TEXT NOT NULL,
    moved_from TEXT,
    writes_to TEXT NOT NULL,
    sequence INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);

CREATE INDEX contacts_conversation ON contacts (conversation);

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
    admin BLOB,
    own_name TEXT NOT NULL,
    own_person BLOB NOT NULL
);

CREATE TABLE members (
    group_id INTEGER NOT NULL REFERENCES groups ON DELETE CASCADE,
    identity BLOB NOT NULL,
    person BLOB NOT NULL,
    name TEXT NOT NULL,
    contact INTEGER REFERENCES contacts ON DELETE SET NULL,
    told_at INTEGER,
    seen_number TEXT,
    seen_at INTEGER,
    differs_since INTEGER,
    PRIMARY KEY (group_id, identity)
);

-- The admin forwards each one only once, or it would show when the phone is online.
CREATE TABLE introductions (
    group_id INTEGER NOT NULL REFERENCES groups ON DELETE CASCADE,
    sender BLOB NOT NULL,
    recipient BLOB NOT NULL,
    PRIMARY KEY (group_id, sender, recipient)
);

CREATE TRIGGER member_added AFTER INSERT ON members BEGIN
    UPDATE conversations SET is_verified = 0 WHERE id = NEW.group_id;
END;

CREATE TRIGGER member_removed AFTER DELETE ON members BEGIN
    UPDATE conversations SET is_verified = 0 WHERE id = OLD.group_id;
    DELETE FROM introductions WHERE group_id = OLD.group_id
        AND OLD.identity IN (sender, recipient);
END;

CREATE TABLE messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    identifier BLOB NOT NULL,
    conversation INTEGER NOT NULL REFERENCES conversations ON DELETE CASCADE,
    author BLOB NOT NULL,
    sender TEXT,
    text TEXT NOT NULL,
    mime TEXT,
    poll TEXT,
    reply_author BLOB,
    reply_message BLOB,
    reply_fingerprint BLOB,
    fingerprint BLOB,
    version INTEGER NOT NULL DEFAULT 0,
    notice TEXT,
    sent_at INTEGER NOT NULL,
    is_forwarded INTEGER NOT NULL DEFAULT 0,
    is_read INTEGER NOT NULL,
    is_seen INTEGER NOT NULL DEFAULT 0,
    hides_delivery INTEGER NOT NULL DEFAULT 0,
    timer INTEGER NOT NULL,
    expires_at INTEGER,
    -- Last, because reading a column after it means reading the whole file.
    file BLOB,
    -- Without the author, a member could block messages by reusing their identifier.
    UNIQUE (conversation, author, identifier)
);

CREATE INDEX messages_expiry ON messages (expires_at) WHERE expires_at IS NOT NULL;

CREATE INDEX messages_identifier ON messages (identifier);

-- Responses can overtake their message, so they do not refer to its row.
CREATE TABLE responses (
    conversation INTEGER NOT NULL REFERENCES conversations ON DELETE CASCADE,
    author BLOB NOT NULL,
    message BLOB NOT NULL,
    fingerprint BLOB NOT NULL,
    person BLOB NOT NULL,
    is_vote INTEGER NOT NULL,
    name TEXT,
    answer TEXT NOT NULL,
    sent_at INTEGER NOT NULL,
    received_at INTEGER NOT NULL,
    PRIMARY KEY (conversation, author, message, person, is_vote)
);

CREATE TRIGGER message_deleted AFTER DELETE ON messages BEGIN
    DELETE FROM responses WHERE conversation = OLD.conversation
        AND author = OLD.author AND message = OLD.identifier;
END;

-- Contacts whose connection was not complete at the removal are told later.
CREATE TABLE removed_devices (
    identity BLOB PRIMARY KEY,
    removed_at INTEGER NOT NULL
);

CREATE TABLE deletions (
    conversation INTEGER NOT NULL REFERENCES conversations ON DELETE CASCADE,
    author BLOB NOT NULL,
    message BLOB NOT NULL,
    received_at INTEGER NOT NULL,
    PRIMARY KEY (conversation, author, message)
);

CREATE TABLE sequences (
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    subject BLOB NOT NULL,
    sequence INTEGER NOT NULL,
    PRIMARY KEY (contact, subject)
);

CREATE TABLE early_messages (
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    identifier BLOB NOT NULL,
    bytes BLOB NOT NULL,
    received_at INTEGER NOT NULL,
    PRIMARY KEY (contact, identifier)
);

CREATE TABLE fragments (
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    message BLOB NOT NULL,
    position INTEGER NOT NULL,
    bytes BLOB NOT NULL,
    received_at INTEGER NOT NULL,
    PRIMARY KEY (contact, message, position)
);

-- The relay still refers to deleted rows, so ids are never used again.
CREATE TABLE outbox (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    message BLOB,
    secret BLOB NOT NULL,
    -- Parts of files are encrypted when they leave, until then they have no blob.
    plain BLOB,
    blob BLOB,
    hash BLOB,
    is_receipt INTEGER NOT NULL,
    is_bulk INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    instance INTEGER,
    stored_at INTEGER
);

CREATE INDEX outbox_message ON outbox (message);
CREATE INDEX outbox_contact ON outbox (contact, stored_at);

CREATE TABLE receipts (
    contact INTEGER NOT NULL REFERENCES contacts ON DELETE CASCADE,
    hash BLOB NOT NULL,
    received_at INTEGER NOT NULL,
    PRIMARY KEY (contact, hash)
);
