-- Guenther's latest text answers in each group, kept past the 14 days of
-- `reply_messages` so that the well-received ones can serve as style examples.
-- Scores are read from `message_reactions`, never stored, so late and removed
-- reactions count. Messages of chat members are not kept here.
CREATE TABLE guenther_answers (
    chat_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    text TEXT NOT NULL,
    PRIMARY KEY (chat_id, message_id)
);

-- Start with the latest 1000 stored answers per group. Media captions have no
-- parent, and stickers are stored as `(sticker E)`.
INSERT INTO
    guenther_answers (chat_id, message_id, text)
SELECT
    chat_id,
    message_id,
    text
FROM
    (
        SELECT
            chat_id,
            message_id,
            text,
            row_number() OVER (
                PARTITION BY
                    chat_id
                ORDER BY
                    message_id DESC
            ) AS position
        FROM
            reply_messages
        WHERE
            chat_id < 0
            AND member_name IS NULL
            AND parent_message_id IS NOT NULL
            AND text IS NOT NULL
            AND text NOT LIKE '(sticker %)'
    )
WHERE
    position <= 1000;
