-- Message reactions, one row per user and reaction on a message, for chat
-- Wrapped. Each Telegram `message_reaction` update carries a user's full new
-- reaction set, so rows for that user and message are replaced on every
-- update. Rows of a user who opted out of a chat are deleted, and reactions
-- recorded before they opt back in stay excluded.
CREATE TABLE message_reactions (
    chat_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    -- Telegram user id, or the (negative) chat id for reactions made on
    -- behalf of a chat.
    user_id INTEGER NOT NULL,
    -- Standard emoji as-is, `custom:<custom_emoji_id>` for custom emoji, or
    -- `paid` for Telegram Stars paid reactions.
    reaction TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (chat_id, message_id, user_id, reaction)
);

CREATE INDEX message_reactions_chat_user ON message_reactions (chat_id, user_id);
