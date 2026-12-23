-- The card whose art is behind a deck's header, if one was picked. The server
-- knows nothing about cards, so any id will do.
ALTER TABLE decks ADD COLUMN banner_card_id uuid;
