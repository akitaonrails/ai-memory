-- Whether the project of an explicit `memory_handoff_begin` baton was guessed
-- (#2620). 1: the call named no destination and nothing identified the caller,
-- so the server's last-active project or default was used. 0: the project was
-- named, matched by `cwd`, or came from the caller's own session. NULL: not
-- recorded, which is every row written before this migration and every
-- automatic baton (those carry their source session instead).
ALTER TABLE handoffs ADD COLUMN scope_inferred INTEGER CHECK (scope_inferred IN (0, 1));
