-- What each card is in a deck for, in its owner's words. A card with none left
-- keeps an empty list, to tell devices.
CREATE TABLE deck_categories (
    user_id    uuid NOT NULL,
    deck_id    uuid NOT NULL,
    oracle_id  uuid NOT NULL,
    categories text[] NOT NULL,
    updated_at bigint NOT NULL,
    version    bigint NOT NULL,
    PRIMARY KEY (user_id, deck_id, oracle_id),
    FOREIGN KEY (user_id, deck_id) REFERENCES decks ON DELETE CASCADE
);
CREATE INDEX deck_categories_version ON deck_categories (user_id, version);
