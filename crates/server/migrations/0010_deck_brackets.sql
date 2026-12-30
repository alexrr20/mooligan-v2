-- The Commander bracket its owner picked for a deck, 1 to 5. Without one, apps
-- estimate it from the cards.
ALTER TABLE decks ADD COLUMN bracket bigint;
