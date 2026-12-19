CREATE TABLE users (
    id         uuid PRIMARY KEY,
    -- Trimmed and lowercase.
    email      text NOT NULL UNIQUE,
    -- The last version given to one of the user's rows. Whoever changes data
    -- locks this row first, so versions become visible in order.
    version    bigint NOT NULL DEFAULT 0,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- One per signed-in device.
CREATE TABLE sessions (
    id           uuid PRIMARY KEY,
    user_id      uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- SHA-256 of the token; the token itself is only on the device.
    token_hash   bytea NOT NULL UNIQUE,
    device_name  text NOT NULL,
    created_at   timestamptz NOT NULL DEFAULT now(),
    -- Only written every few minutes.
    last_used_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX sessions_user ON sessions (user_id);

-- The live sign-in code of an address, at most one.
CREATE TABLE login_codes (
    email      text PRIMARY KEY,
    -- HMAC of the address and the code, keyed by the server's AUTH_SECRET.
    code_hash  bytea NOT NULL,
    expires_at timestamptz NOT NULL,
    -- Wrong guesses so far.
    attempts   int NOT NULL DEFAULT 0
);
CREATE INDEX login_codes_expiry ON login_codes (expires_at);

-- Counters that start over when they expire.
CREATE TABLE rate_limits (
    -- HMAC of what is limited and for whom, so no addresses are kept.
    bucket     bytea PRIMARY KEY,
    count      int NOT NULL,
    expires_at timestamptz NOT NULL
);
CREATE INDEX rate_limits_expiry ON rate_limits (expires_at);

-- Kept for good: a device may resend a batch after any time offline.
CREATE TABLE applied_batches (
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    batch_id   uuid NOT NULL,
    applied_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (user_id, batch_id)
);

-- User data. Nothing is ever removed, so that devices hear of removals:
-- deleted decks are marked and empty slots have quantity 0. Times are Unix
-- ms, as in the protocol.

CREATE TABLE decks (
    user_id     uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    -- Chosen by the client, so only unique within the user: someone else
    -- using the same id must make no difference.
    id          uuid NOT NULL,
    name        text NOT NULL,
    format      text,
    description text NOT NULL,
    deleted     boolean NOT NULL,
    created_at  bigint NOT NULL,
    updated_at  bigint NOT NULL,
    version     bigint NOT NULL,
    PRIMARY KEY (user_id, id)
);
CREATE INDEX decks_version ON decks (user_id, version);

CREATE TABLE deck_cards (
    user_id    uuid NOT NULL,
    deck_id    uuid NOT NULL,
    board      text NOT NULL,
    card_id    uuid NOT NULL,
    oracle_id  uuid NOT NULL,
    quantity   bigint NOT NULL CHECK (quantity >= 0),
    updated_at bigint NOT NULL,
    version    bigint NOT NULL,
    PRIMARY KEY (user_id, deck_id, board, card_id),
    FOREIGN KEY (user_id, deck_id) REFERENCES decks ON DELETE CASCADE
);
CREATE INDEX deck_cards_version ON deck_cards (user_id, version);

CREATE TABLE collection_cards (
    user_id    uuid NOT NULL REFERENCES users ON DELETE CASCADE,
    card_id    uuid NOT NULL,
    finish     text NOT NULL,
    condition  text NOT NULL,
    lang       text NOT NULL,
    oracle_id  uuid NOT NULL,
    quantity   bigint NOT NULL CHECK (quantity >= 0),
    updated_at bigint NOT NULL,
    version    bigint NOT NULL,
    PRIMARY KEY (user_id, card_id, finish, condition, lang)
);
CREATE INDEX collection_cards_version ON collection_cards (user_id, version);
