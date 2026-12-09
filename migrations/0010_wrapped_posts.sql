-- Chats that got the Wrapped post after a season finale, so each chat gets
-- it once per season, also across restarts.
CREATE TABLE wrapped_posts (
    chat_id INTEGER NOT NULL,
    season INTEGER NOT NULL CHECK (season > 0),
    posted_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    PRIMARY KEY (chat_id, season)
);
