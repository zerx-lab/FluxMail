-- Preserve usage across derived index invalidation (moves, snoozes, etc.).
-- Only deletion or replacement of the actual MIME source forgets its parts.
-- `recent` moves with every recorded or cleared use: it orders them, and
-- unlike `revision` says nothing about any other list of files.
ALTER TABLE attachment_revision ADD COLUMN recent INTEGER NOT NULL DEFAULT 0;
CREATE TABLE attachment_pins (
    message_id INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    part TEXT NOT NULL,
    PRIMARY KEY (message_id, part)
) STRICT;
CREATE TABLE attachment_recent (
    message_id INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    part TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    PRIMARY KEY (message_id, part)
) STRICT;
CREATE TABLE attachment_sends (
    outbox_id INTEGER NOT NULL REFERENCES outbox (id) ON DELETE CASCADE,
    message_id INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    part TEXT NOT NULL,
    PRIMARY KEY (outbox_id, message_id, part)
) STRICT;
CREATE INDEX attachment_sends_source ON attachment_sends (message_id);

-- Rust backfills Unicode search terms from message headers in this transaction.
CREATE TABLE attachment_contacts (
    message_id INTEGER PRIMARY KEY REFERENCES attachment_index (message_id) ON DELETE CASCADE,
    sender TEXT NOT NULL,
    recipients TEXT NOT NULL
) STRICT;
CREATE TRIGGER attachment_usage_invalidate AFTER UPDATE OF generation ON attachment_index BEGIN
    DELETE FROM attachment_contacts WHERE message_id = NEW.message_id;
    DELETE FROM attachment_recent WHERE message_id = NEW.message_id;
    DELETE FROM attachment_sends WHERE message_id = NEW.message_id;
END;

CREATE TRIGGER attachment_pin_delete AFTER DELETE ON message_parts BEGIN
    DELETE FROM attachment_pins WHERE message_id = OLD.message_id AND part = OLD.part;
END;
