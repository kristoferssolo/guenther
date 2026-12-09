-- Guenther's verdict on one person's Wrapped, written by the LLM once per
-- chat, season, and person, then served from here. Rows of a user who opts
-- out of a chat are deleted.
CREATE TABLE wrapped_verdicts (
    chat_id INTEGER NOT NULL,
    season INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    verdict TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (chat_id, season, user_id)
);
