-- Changed after restoring a backup (tools/after-restore.sql): devices then
-- see that what they last synced may be gone, and sync from the start.
CREATE TABLE server_epoch (
    id    int PRIMARY KEY CHECK (id = 1),
    epoch uuid NOT NULL
);
INSERT INTO server_epoch (id, epoch) VALUES (1, gen_random_uuid());
