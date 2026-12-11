-- Let captions and replies use an emoji. The no-emoji line is replaced in the
-- active rules only where it is a whole line worded as seeded, so a new version
-- keeps the rest of any text saved with `/prompt`, and rules without that line
-- stay as they are. Newlines pad the text so the first and last lines match
-- as whole lines too.
WITH
    active AS (
        SELECT
            id,
            name,
            char(10) || text || char(10) AS padded
        FROM
            prompt_versions AS version
        WHERE
            name IN ('caption_rules', 'reply_rules')
            AND id = (
                SELECT
                    max(id)
                FROM
                    prompt_versions
                WHERE
                    name = version.name
            )
    ),
    replaced AS (
        SELECT
            id,
            name,
            padded,
            replace(
                padded,
                char(10) || '- No hashtags, emojis, links, @mentions, or surrounding quotation marks.' || char(10),
                char(10) || '- No hashtags, links, @mentions, or surrounding quotation marks. An emoji is fine when it adds something, but never more than one.' || char(10)
            ) AS new_padded
        FROM
            active
    )
INSERT INTO
    prompt_versions (name, text, created_at)
SELECT
    name,
    substr(new_padded, 2, length(new_padded) - 2),
    CURRENT_TIMESTAMP
FROM
    replaced
WHERE
    new_padded <> padded
ORDER BY
    id;
