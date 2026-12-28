-- What I study (#26): topics, question/answer cards and the log of my ratings.
-- Times are Unix seconds.

CREATE TABLE topics (
    id         INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL CHECK (name != ''),
    color      TEXT    NOT NULL DEFAULT '#4c8dff',
    active     INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at INTEGER NOT NULL
);

CREATE TABLE cards (
    id             INTEGER PRIMARY KEY,
    topic_id       INTEGER NOT NULL REFERENCES topics (id) ON DELETE CASCADE,
    question       TEXT    NOT NULL CHECK (question != ''),
    answer         TEXT    NOT NULL CHECK (answer != ''),
    source         TEXT    NOT NULL DEFAULT '', -- book, page, link; optional
    due            INTEGER NOT NULL,            -- a new card is due at once
    -- FSRS state, written only when a card is rated (#27). The fields of
    -- rs_fsrs::Card, less elapsed_days, which it works out from last_review.
    state          INTEGER NOT NULL DEFAULT 0
                   CHECK (state IN (0, 1, 2, 3)), -- new, learning, review, relearning
    stability      REAL    NOT NULL DEFAULT 0,
    difficulty     REAL    NOT NULL DEFAULT 0,
    scheduled_days INTEGER NOT NULL DEFAULT 0,
    reps           INTEGER NOT NULL DEFAULT 0,
    lapses         INTEGER NOT NULL DEFAULT 0,
    last_review    INTEGER,
    created_at     INTEGER NOT NULL,
    CHECK ((state = 0) = (last_review IS NULL))
);

CREATE INDEX cards_by_topic ON cards (topic_id);
CREATE INDEX cards_by_due ON cards (due);

CREATE TABLE review_log (
    id          INTEGER PRIMARY KEY,
    card_id     INTEGER NOT NULL REFERENCES cards (id) ON DELETE CASCADE,
    rating      INTEGER NOT NULL CHECK (rating IN (1, 2, 3, 4)), -- again, hard, good, easy
    reviewed_at INTEGER NOT NULL
);

CREATE INDEX review_log_by_card ON review_log (card_id);
