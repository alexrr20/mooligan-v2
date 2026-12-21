-- What others find an account by: chosen by its owner, never the email.
-- Stored lowercase (the protocol's `validate::normalize_username`), so the
-- uniqueness is case-insensitive. Once set it can change, not go back to
-- null.
ALTER TABLE users ADD COLUMN username text UNIQUE;
-- Who may read the account's collection besides itself.
ALTER TABLE users ADD COLUMN collection_visibility text NOT NULL DEFAULT 'private'
    CHECK (collection_visibility IN ('private', 'friends'));

-- Changes to the tables below between two people are made while holding a
-- lock on each of them (see src/friends.rs). Deleting either account removes
-- the rows (`ON DELETE CASCADE` on both sides).

-- Unanswered friend requests. One from someone the recipient blocks is kept
-- but never shown, so the sender can't tell.
CREATE TABLE friend_requests (
    sender_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    recipient_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (sender_id, recipient_id),
    CHECK (sender_id <> recipient_id)
);
CREATE INDEX friend_requests_recipient ON friend_requests (recipient_id);

-- Two rows per friendship, one for each side, made and removed together:
-- every lookup is then by `user_id` alone.
CREATE TABLE friendships (
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    friend_id  uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- The same in both rows.
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, friend_id),
    CHECK (user_id <> friend_id)
);
CREATE INDEX friendships_friend ON friendships (friend_id);

CREATE TABLE blocks (
    blocker_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    blocked_id uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (blocker_id, blocked_id),
    CHECK (blocker_id <> blocked_id)
);
CREATE INDEX blocks_blocked ON blocks (blocked_id);
