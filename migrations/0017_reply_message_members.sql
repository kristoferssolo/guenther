-- Who wrote each member's message in a reply thread, so that opting out can
-- delete it. NULL for Guenther's own messages, and for members' messages
-- stored earlier that `chat_messages` does not have, which expire after 14
-- days.
ALTER TABLE
    reply_messages
ADD
    COLUMN member_id INTEGER;

UPDATE
    reply_messages
SET
    member_id = (
        SELECT
            sender_id
        FROM
            chat_messages AS message
        WHERE
            message.chat_id = reply_messages.chat_id
            AND message.message_id = reply_messages.message_id
    )
WHERE
    member_name IS NOT NULL;

CREATE INDEX reply_messages_member ON reply_messages (chat_id, member_id);
