-- Broadcast inbox messages (#2855).
--
-- `broadcast = 1` marks mail every session of the recipient project may claim
-- once. Claiming does not change the message's state: it stays 'pending' until
-- its sender cancels it or it expires (V124), and each claim is one row in
-- `agent_message_receipts`. The primary key makes a second claim by the same
-- session impossible. Existing rows get 0 and keep claim-once delivery.
--
-- A receipt belongs to its message and to its claiming session and leaves
-- with either: deleting the message (purge, forget sweep, project purge) or
-- the session cascades it. Receipts carry no project coordinate of their own;
-- they are only read joined to their message, whose coordinate moves with a
-- project rename or merge. A future rebuild of `agent_messages` must keep
-- these rows, since dropping the table would cascade them away.
ALTER TABLE agent_messages ADD COLUMN broadcast INTEGER NOT NULL DEFAULT 0
    CHECK (broadcast IN (0, 1));

CREATE TABLE agent_message_receipts (
    message_id       BLOB NOT NULL REFERENCES agent_messages(id) ON DELETE CASCADE,
    session_id       BLOB NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    claimed_at       INTEGER NOT NULL,
    claimed_by_agent TEXT NOT NULL,
    claimed_by_user  TEXT,
    PRIMARY KEY (message_id, session_id)
) WITHOUT ROWID;

CREATE INDEX idx_message_receipts_session ON agent_message_receipts(session_id);
