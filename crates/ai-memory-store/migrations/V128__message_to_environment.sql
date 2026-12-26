-- Address a message to a declared environment label (#3008).
--
-- NULL keeps today's delivery, and every message queued before this
-- migration stays NULL. A non-NULL value is a label such as `laptop` or
-- `ci-runner-2`: only a claim that declares the same label can take the
-- message. The label is routing inside a project the claimant is already
-- authorized for, like `to_agent`, never proof of identity. The CHECK mirrors
-- the `EnvironmentLabel` grammar, `[a-z0-9][a-z0-9._-]{0,63}`, as defence in
-- depth behind the typed parse.
ALTER TABLE agent_messages ADD COLUMN to_environment TEXT
    CHECK (to_environment IS NULL OR (
        length(to_environment) BETWEEN 1 AND 64
        AND to_environment NOT GLOB '*[^a-z0-9._-]*'
        AND substr(to_environment, 1, 1) GLOB '[a-z0-9]'
    ));
