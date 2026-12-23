-- The cards whose art is the avatar and the banner. The server knows nothing
-- about cards, so any id will do.
ALTER TABLE users ADD COLUMN avatar_card_id uuid;
ALTER TABLE users ADD COLUMN banner_card_id uuid;
