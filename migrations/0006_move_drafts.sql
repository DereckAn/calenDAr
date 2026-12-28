-- Days the AI suggested for the week's tasks, and weeks for the month's goals
-- (#59), waiting for me to accept or reject. At most one per task. Only
-- accepting one moves the task.
CREATE TABLE move_drafts (
    task_id INTEGER PRIMARY KEY REFERENCES tasks (id) ON DELETE CASCADE,
    -- as in tasks: 'today' = the day `date`, 'week' = the week starting then
    horizon TEXT    NOT NULL CHECK (horizon IN ('today', 'week')),
    date    TEXT    NOT NULL, -- local 'YYYY-MM-DD'
    reason  TEXT    NOT NULL
);
