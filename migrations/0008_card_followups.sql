-- The missed card a follow-up question came from (#73). NULL for other cards.
ALTER TABLE cards ADD COLUMN followup_of INTEGER REFERENCES cards (id) ON DELETE SET NULL;
