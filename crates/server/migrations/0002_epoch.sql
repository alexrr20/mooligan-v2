-- The server's half of the epoch devices get. Changed after restoring a
-- backup (tools/after-restore.sql): devices then see that what they last
-- synced may be gone, and sync from the start.
CREATE TABLE server_epoch (
    id    int PRIMARY KEY CHECK (id = 1),
    epoch uuid NOT NULL
);
INSERT INTO server_epoch (id, epoch) VALUES (1, gen_random_uuid());

-- The account's half of the epoch: changed when one of its devices turns
-- out to be ahead of the database (a restore without the script), so that
-- its other devices hear of it and nobody else's do.
ALTER TABLE users ADD COLUMN epoch uuid NOT NULL DEFAULT gen_random_uuid();
