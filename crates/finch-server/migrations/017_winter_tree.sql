CREATE TABLE winter_ornaments (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    day INTEGER NOT NULL,
    style TEXT NOT NULL,
    PRIMARY KEY (day, user_id)
);
