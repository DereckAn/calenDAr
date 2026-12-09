-- Weekly routine blocks, time on blocks, daily notes and reviews (#36).
-- Times are Unix seconds; dates are local 'YYYY-MM-DD' text.

-- A weekly template: today's blocks are computed from it, not stored per day.
CREATE TABLE routine_blocks (
    id           INTEGER PRIMARY KEY,
    name         TEXT    NOT NULL,
    color        TEXT    NOT NULL DEFAULT '#ffb000',
    -- 'mon,tue,wed': lowercase three-letter days, comma separated
    weekdays     TEXT    NOT NULL CHECK (
                     weekdays != '' AND trim(
                         replace(replace(replace(replace(replace(replace(replace(weekdays,
                             'mon', ''), 'tue', ''), 'wed', ''), 'thu', ''), 'fri', ''),
                             'sat', ''), 'sun', ''),
                         ',') = ''),
    -- local 'HH:MM'
    start_time   TEXT    NOT NULL CHECK (
                     start_time GLOB '[0-2][0-9]:[0-5][0-9]' AND start_time < '24:00'),
    duration_min INTEGER NOT NULL CHECK (duration_min > 0 AND duration_min <= 1440),
    project_id   INTEGER REFERENCES projects (id) ON DELETE SET NULL,
    topic_id     INTEGER, -- study topic; #26 creates the topics table
    active       INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at   INTEGER NOT NULL,
    CHECK (project_id IS NULL OR topic_id IS NULL)
);

-- A time entry now belongs to a task or a routine block, exactly one.
-- SQLite can't add a CHECK to an existing table, so rebuild it.
CREATE TABLE time_entries_new (
    id         INTEGER PRIMARY KEY,
    task_id    INTEGER REFERENCES tasks (id) ON DELETE CASCADE,
    block_id   INTEGER REFERENCES routine_blocks (id) ON DELETE CASCADE,
    started_at INTEGER NOT NULL,
    ended_at   INTEGER CHECK (ended_at IS NULL OR ended_at >= started_at),
    CHECK ((task_id IS NULL) != (block_id IS NULL))
);
INSERT INTO time_entries_new (id, task_id, started_at, ended_at)
    SELECT id, task_id, started_at, ended_at FROM time_entries;
DROP TABLE time_entries;
ALTER TABLE time_entries_new RENAME TO time_entries;

-- At most one running entry, task or block.
CREATE UNIQUE INDEX time_entries_one_running ON time_entries ((ended_at IS NULL)) WHERE ended_at IS NULL;
CREATE INDEX time_entries_by_start ON time_entries (started_at);

-- What I did / learned in a block or on a task.
CREATE TABLE daily_notes (
    id         INTEGER PRIMARY KEY,
    date       TEXT    NOT NULL,
    block_id   INTEGER REFERENCES routine_blocks (id) ON DELETE SET NULL,
    task_id    INTEGER REFERENCES tasks (id) ON DELETE SET NULL,
    text       TEXT    NOT NULL CHECK (text != ''),
    created_at INTEGER NOT NULL
);

CREATE INDEX daily_notes_by_date ON daily_notes (date);

-- One per day; regenerating overwrites it.
CREATE TABLE daily_reviews (
    date         TEXT    PRIMARY KEY,
    stats_json   TEXT    NOT NULL CHECK (json_valid(stats_json)),
    summary_text TEXT    NOT NULL,
    generated_at INTEGER NOT NULL
);
