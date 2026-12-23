-- A deck can have foil and nonfoil copies of a printing, each in a slot of its
-- own. The cards there are so far were all nonfoil.
ALTER TABLE deck_cards ADD COLUMN finish text NOT NULL DEFAULT 'nonfoil';
ALTER TABLE deck_cards ALTER COLUMN finish DROP DEFAULT;
ALTER TABLE deck_cards DROP CONSTRAINT deck_cards_pkey;
ALTER TABLE deck_cards ADD PRIMARY KEY (user_id, deck_id, board, card_id, finish);
