-- Short notes the model keeps on each chat and its members, taken from
-- `chat_messages` and added to reply and caption prompts. Notes never cross
-- chats. When a user opts out of a chat, their notes, the notes that name
-- them, and all notes on the chat itself are deleted.
CREATE TABLE memory_notes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id INTEGER NOT NULL,
    -- The member the note is about; NULL for a note on the chat as a whole.
    user_id INTEGER,
    text TEXT NOT NULL,
    -- When the newest message the note was based on was sent.
    as_of TEXT NOT NULL
);

CREATE INDEX memory_notes_chat_user ON memory_notes (chat_id, user_id);

-- How far each chat's messages have been read for notes. A chat without a row
-- has not been started. Reading goes by `(created_at, message_id)`, first
-- through the whole stored history and then through new messages.
CREATE TABLE memory_progress (
    chat_id INTEGER PRIMARY KEY,
    -- The last message read. The empty string sorts before every timestamp.
    read_created_at TEXT NOT NULL DEFAULT '',
    read_message_id INTEGER NOT NULL DEFAULT 0,
    -- When the first pass over the stored history finished.
    history_read_at TEXT,
    messages_read INTEGER NOT NULL DEFAULT 0,
    batches_read INTEGER NOT NULL DEFAULT 0,
    -- No model call for the chat before this time.
    next_run_at TEXT NOT NULL DEFAULT '',
    -- Failed attempts at the current batch, and how many of them were the
    -- model not answering it usably rather than the service being down.
    failures INTEGER NOT NULL DEFAULT 0,
    rejections INTEGER NOT NULL DEFAULT 0,
    -- Changes with every save, opt-out, `/memory forget`, and admin reset, so
    -- notes written from messages read before one of them are not saved.
    revision INTEGER NOT NULL DEFAULT 0
);

-- Members who deleted their notes with `/memory forget`. Their messages up to
-- then are not read for notes again.
CREATE TABLE memory_forgets (
    chat_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    forgotten_at TEXT NOT NULL,
    PRIMARY KEY (chat_id, user_id)
);
