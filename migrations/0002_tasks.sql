-- Projects, tasks and time tracking (#21).
-- Times are Unix seconds; dates are local 'YYYY-MM-DD' text.

CREATE TABLE projects (
    id         INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL,
    color      TEXT    NOT NULL DEFAULT '#4c8dff',
    status     TEXT    NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'done')),
    created_at INTEGER NOT NULL
);

CREATE TABLE tasks (
    id              INTEGER PRIMARY KEY,
    project_id      INTEGER REFERENCES projects (id) ON DELETE SET NULL,
    title           TEXT    NOT NULL,
    notes           TEXT    NOT NULL DEFAULT '',
    due_date        TEXT,              -- deadline, optional
    scheduled_start INTEGER,           -- set = on the timeline (appointments too)
    duration_min    INTEGER CHECK (duration_min > 0), -- estimate, or length once scheduled
    horizon         TEXT    NOT NULL DEFAULT 'today'
                    CHECK (horizon IN ('today', 'week', 'month', 'someday')),
    horizon_date    TEXT,              -- the day, or the week's / month's first day
    status          TEXT    NOT NULL DEFAULT 'todo' CHECK (status IN ('todo', 'doing', 'done')),
    done_at         INTEGER,
    created_at      INTEGER NOT NULL,
    CHECK ((horizon = 'someday') = (horizon_date IS NULL)),
    CHECK ((status = 'done') = (done_at IS NOT NULL))
);

CREATE INDEX tasks_by_horizon ON tasks (horizon, horizon_date);
CREATE INDEX tasks_by_scheduled ON tasks (scheduled_start);
-- "Doing now" is one task at a time (#25).
CREATE UNIQUE INDEX tasks_one_doing ON tasks (status) WHERE status = 'doing';

-- One row per start/stop. #36 adds block_id for routine blocks, so task_id may be NULL then.
CREATE TABLE time_entries (
    id         INTEGER PRIMARY KEY,
    task_id    INTEGER REFERENCES tasks (id) ON DELETE CASCADE,
    started_at INTEGER NOT NULL,
    ended_at   INTEGER CHECK (ended_at IS NULL OR ended_at >= started_at)
);

-- At most one running entry.
CREATE UNIQUE INDEX time_entries_one_running ON time_entries ((ended_at IS NULL)) WHERE ended_at IS NULL;
