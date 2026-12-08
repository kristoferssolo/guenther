-- Group messages, one row each, for chat Wrapped. Rows of a user who opted
-- out of a chat are deleted, and replies to them keep no sender id, until
-- the user opts back in. Earlier messages stay excluded.
CREATE TABLE chat_messages (
    chat_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    -- Telegram user id, or the (negative) chat id for messages sent on
    -- behalf of a chat.
    sender_id INTEGER NOT NULL,
    -- The sender's name when the message was sent.
    sender_name TEXT NOT NULL,
    sender_is_bot INTEGER NOT NULL CHECK (sender_is_bot IN (0, 1)),
    created_at TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (
        kind IN (
            'text',
            'photo',
            'video',
            'animation',
            'sticker',
            'voice',
            'video_note',
            'audio',
            'document',
            'poll',
            'other'
        )
    ),
    -- Message text or media caption.
    text TEXT,
    -- Unicode scalar values in `text`; 0 without text.
    char_len INTEGER NOT NULL CHECK (char_len >= 0),
    reply_to_message_id INTEGER,
    -- Taken from the reply when the message arrives; NULL when unknown.
    reply_to_sender_id INTEGER,
    media_group_id TEXT,
    is_forward INTEGER NOT NULL CHECK (is_forward IN (0, 1)),
    -- Voice messages, video notes, and videos only.
    duration_secs INTEGER CHECK (duration_secs >= 0),
    -- Stickers and animations only. `file_unique_id` is stable and groups
    -- repeats; `file_id` is what the bot needs to send the file again.
    file_unique_id TEXT,
    file_id TEXT,
    sticker_set_name TEXT,
    sticker_emoji TEXT,
    source TEXT NOT NULL CHECK (source IN ('live', 'import')),
    edited_at TEXT,
    PRIMARY KEY (chat_id, message_id)
);

CREATE INDEX chat_messages_chat_created ON chat_messages (chat_id, created_at);

CREATE INDEX chat_messages_chat_sender ON chat_messages (chat_id, sender_id);

-- Users who opted out of a chat. Their messages, and the reply sender id of
-- replies to them, are recorded only from the opt-in message on: sent after
-- `recorded_since`, or in that second with an id of at least
-- `recorded_from_message_id`.
CREATE TABLE chat_message_optouts (
    chat_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    -- When the user opted back in; NULL while opted out.
    recorded_since TEXT,
    recorded_from_message_id INTEGER,
    -- The latest applied `/wrapped` command. Older and redelivered commands
    -- are ignored, so replayed updates cannot undo a newer choice.
    command_message_id INTEGER NOT NULL,
    PRIMARY KEY (chat_id, user_id),
    CHECK ((recorded_since IS NULL) = (recorded_from_message_id IS NULL))
);
