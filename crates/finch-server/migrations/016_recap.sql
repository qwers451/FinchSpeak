CREATE TABLE voice_recap (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    year INTEGER NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    seconds INTEGER NOT NULL,
    PRIMARY KEY (user_id, year, kind, target)
);
