-- Private conversations have no channel id and never join channel history/search.
CREATE TABLE direct_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sender_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    recipient_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    nonce TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(sender_id, nonce),
    CHECK (sender_id <> recipient_id)
);
CREATE INDEX direct_pair ON direct_messages(sender_id, recipient_id, id);

CREATE TABLE direct_inbox (
    owner_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    peer_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    last_id INTEGER NOT NULL,
    read_id INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(owner_id, peer_id)
);

CREATE TRIGGER direct_delivery AFTER INSERT ON direct_messages BEGIN
    INSERT INTO direct_inbox (owner_id, peer_id, last_id)
    VALUES (NEW.sender_id, NEW.recipient_id, NEW.id), (NEW.recipient_id, NEW.sender_id, NEW.id)
    ON CONFLICT(owner_id, peer_id) DO UPDATE SET last_id = excluded.last_id;
END;
