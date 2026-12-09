-- Routine blocks I skipped on a day (#39). Starting the block again clears it.
CREATE TABLE block_skips (
    date       TEXT    NOT NULL, -- local 'YYYY-MM-DD'
    block_id   INTEGER NOT NULL REFERENCES routine_blocks (id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (date, block_id)
);
