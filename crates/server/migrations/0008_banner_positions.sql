-- What part of a deck's banner shows, 0 (the top of the art) to 1000 (its
-- bottom), if it was changed.
ALTER TABLE decks ADD COLUMN banner_position bigint;
