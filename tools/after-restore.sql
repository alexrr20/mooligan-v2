-- Run once on a database restored from a backup, before the server uses it:
--
--     psql "$EXTERNAL_DATABASE_URL" -f tools/after-restore.sql
--
-- Devices that synced after the backup was made then notice and sync from
-- the start. What the backup has wins; decks and collection entries it has
-- no record of come back from the devices that have them; edits not synced
-- yet are kept. (Without this, the server changes an account's epoch itself
-- when one of its devices turns out to be ahead of it, but some devices may
-- first miss changes made after the restore.)
--
-- This changes the server's half of the epoch, and so every account's.

UPDATE server_epoch SET epoch = gen_random_uuid();

-- Decks made private after the backup was made are public again, and their
-- owners aren't told. To make every deck private instead, for their owners to
-- make public again:
--
-- UPDATE decks SET public = FALSE WHERE public;

-- Accounts deleted after the backup was made are back. Their ids are in the
-- server's log, in lines like "deleted account <id>". Delete them again:
--
-- DELETE FROM users WHERE id IN ('<id>', '<id>');
--
-- Devices signed out after the backup was made are signed in again; they
-- can be signed out once more from the device list.
