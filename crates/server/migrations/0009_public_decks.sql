-- Whether others can see a deck: everyone with an account, as long as its
-- owner has a username. The rule is in src/decks.rs.
ALTER TABLE decks ADD COLUMN public boolean NOT NULL DEFAULT false;
-- Unix ms: when it was first made public. Kept while it's private again, so
-- that going back and forth doesn't put a deck in front of newer ones.
ALTER TABLE decks ADD COLUMN published_at bigint;
CREATE INDEX decks_public ON decks (published_at DESC) WHERE public AND NOT deleted;

-- What people did with a deck. Not in `decks`: that one's rows are versioned,
-- and an owner's devices needn't hear of every view. All of it goes when the
-- deck is deleted, which only marks its row, so src/sync.rs sees to it.

-- Only a number: who looked isn't kept.
CREATE TABLE deck_views (
    owner_id uuid NOT NULL,
    deck_id  uuid NOT NULL,
    views    bigint NOT NULL,
    PRIMARY KEY (owner_id, deck_id),
    FOREIGN KEY (owner_id, deck_id) REFERENCES decks ON DELETE CASCADE
);

CREATE TABLE deck_likes (
    owner_id   uuid NOT NULL,
    deck_id    uuid NOT NULL,
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (owner_id, deck_id, user_id),
    FOREIGN KEY (owner_id, deck_id) REFERENCES decks ON DELETE CASCADE,
    CHECK (user_id <> owner_id)
);
CREATE INDEX deck_likes_user ON deck_likes (user_id);

CREATE TABLE deck_comments (
    -- Chosen by the client, at random, so that a retry finds it.
    id         uuid PRIMARY KEY,
    -- The order they're listed in.
    seq        bigint GENERATED ALWAYS AS IDENTITY,
    owner_id   uuid NOT NULL,
    deck_id    uuid NOT NULL,
    author_id  uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    text       text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (owner_id, deck_id) REFERENCES decks ON DELETE CASCADE
);
CREATE INDEX deck_comments_deck ON deck_comments (owner_id, deck_id, seq);
CREATE INDEX deck_comments_author ON deck_comments (author_id);
