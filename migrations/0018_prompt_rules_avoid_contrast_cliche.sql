-- Stop captions and replies from falling back on the "that's not X, that's Y"
-- contrast formula. The new rule is appended to the active caption and reply
-- rules, keeping any edits saved with `/prompt`, unless that line is already
-- there.
WITH
    rule(line) AS (
        VALUES
            (
                '- Never use the "that''s not X, that''s Y" contrast formula (or variants like "it''s not X, it''s Y" or "this isn''t X, it''s Y"). Say what it is directly instead of framing it by what it is not.'
            )
    ),
    active AS (
        SELECT
            id,
            name,
            rtrim(text, char(13) || char(10)) AS trimmed,
            char(10) || replace(text, char(13) || char(10), char(10)) || char(10) AS normalized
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
    )
INSERT INTO
    prompt_versions (name, text, created_at)
SELECT
    active.name,
    CASE
        WHEN active.trimmed = '' THEN rule.line
        ELSE active.trimmed || char(10) || rule.line
    END,
    CURRENT_TIMESTAMP
FROM
    active
    CROSS JOIN rule
WHERE
    instr(
        active.normalized,
        char(10) || rule.line || char(10)
    ) = 0
ORDER BY
    active.id;
