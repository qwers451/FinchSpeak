CREATE TABLE member_activity_daily (
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    day INTEGER NOT NULL,
    online_seconds INTEGER NOT NULL,
    voice_seconds INTEGER NOT NULL,
    PRIMARY KEY (user_id, day)
);

CREATE INDEX idx_member_activity_day ON member_activity_daily(day);
CREATE INDEX idx_messages_author_created ON messages(author_id, created_at);
