-- Times Claude suggested for tasks (#58), waiting for me to accept or reject.
-- At most one per task. Only accepting one sets tasks.scheduled_start.
CREATE TABLE plan_drafts (
    task_id      INTEGER PRIMARY KEY REFERENCES tasks (id) ON DELETE CASCADE,
    date         TEXT    NOT NULL, -- the day planned, local 'YYYY-MM-DD'
    start_at     INTEGER NOT NULL, -- Unix seconds
    duration_min INTEGER NOT NULL CHECK (duration_min > 0),
    reason       TEXT    NOT NULL
);
