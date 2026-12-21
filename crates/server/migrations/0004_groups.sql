-- Groups of cards: binders, cards for sale, wishlists. Kept like decks and
-- their cards: deleted groups are marked, emptied entries have quantity 0.

CREATE TABLE card_groups (
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Chosen by the client, so only unique within the user.
    id         uuid NOT NULL,
    name       text NOT NULL,
    -- 'owned' or 'wanted'; never changes.
    kind       text NOT NULL,
    deleted    boolean NOT NULL,
    created_at bigint NOT NULL,
    updated_at bigint NOT NULL,
    version    bigint NOT NULL,
    PRIMARY KEY (user_id, id)
);
CREATE INDEX card_groups_version ON card_groups (user_id, version);

CREATE TABLE group_cards (
    user_id    uuid NOT NULL,
    group_id   uuid NOT NULL,
    card_id    uuid NOT NULL,
    finish     text NOT NULL,
    condition  text NOT NULL,
    lang       text NOT NULL,
    oracle_id  uuid NOT NULL,
    quantity   bigint NOT NULL CHECK (quantity >= 0),
    updated_at bigint NOT NULL,
    version    bigint NOT NULL,
    PRIMARY KEY (user_id, group_id, card_id, finish, condition, lang),
    FOREIGN KEY (user_id, group_id) REFERENCES card_groups ON DELETE CASCADE
);
CREATE INDEX group_cards_version ON group_cards (user_id, version);
