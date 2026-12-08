CREATE TABLE race_predictions (
    chat_id INTEGER NOT NULL,
    season INTEGER NOT NULL CHECK (season > 0),
    round INTEGER NOT NULL CHECK (round > 0),
    user_id INTEGER NOT NULL,
    user_name TEXT NOT NULL,
    p1 TEXT NOT NULL,
    p2 TEXT NOT NULL,
    p3 TEXT NOT NULL,
    submitted_at TEXT NOT NULL,
    PRIMARY KEY (chat_id, season, round, user_id),
    CHECK (p1 <> p2 AND p1 <> p3 AND p2 <> p3)
);

CREATE TABLE race_results (
    season INTEGER NOT NULL CHECK (season > 0),
    round INTEGER NOT NULL CHECK (round > 0),
    race_name TEXT NOT NULL,
    p1 TEXT NOT NULL,
    p2 TEXT NOT NULL,
    p3 TEXT NOT NULL,
    fetched_at TEXT NOT NULL,
    PRIMARY KEY (season, round),
    CHECK (p1 <> p2 AND p1 <> p3 AND p2 <> p3)
);
