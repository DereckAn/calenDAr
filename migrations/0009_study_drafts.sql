-- Times the AI suggested to re-study a weak topic (#74), waiting for me to
-- accept or reject. At most one per topic. Accepting one creates a task.
CREATE TABLE study_drafts (
    topic_id     INTEGER PRIMARY KEY REFERENCES topics (id) ON DELETE CASCADE,
    date         TEXT    NOT NULL, -- the day planned, local 'YYYY-MM-DD'
    start_at     INTEGER NOT NULL, -- Unix seconds
    duration_min INTEGER NOT NULL CHECK (duration_min > 0),
    reason       TEXT    NOT NULL
);
