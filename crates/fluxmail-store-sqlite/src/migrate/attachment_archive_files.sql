-- The files of old mail are listed among those of stored mail, by the same
-- query: they get rows like `attachment_files`, and their message the folded
-- texts of `attachment_index` and `attachment_contacts`. What an earlier look
-- found has none of these (SQLite folds ASCII only), so looks start over.
DROP TRIGGER attachment_archive_stored;
DROP TABLE attachment_archive;
DELETE FROM attachment_coverage;

CREATE TABLE attachment_archive (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id INTEGER NOT NULL REFERENCES accounts (id) ON DELETE CASCADE,
    mailbox_id INTEGER NOT NULL REFERENCES mailboxes (id) ON DELETE CASCADE,
    -- The IMAP UID in decimal, or the server's own id.
    remote TEXT NOT NULL,
    date INTEGER NOT NULL,
    subject TEXT NOT NULL,
    sender TEXT NOT NULL,
    recipients TEXT NOT NULL,
    context TEXT NOT NULL,
    sender_search TEXT NOT NULL,
    recipients_search TEXT NOT NULL,
    file_count INTEGER NOT NULL,
    UNIQUE (mailbox_id, remote)
) STRICT;
CREATE INDEX attachment_archive_date ON attachment_archive (account_id, date DESC, id);
CREATE INDEX attachment_archive_remote ON attachment_archive (account_id, remote);

CREATE TABLE attachment_archive_files (
    archive_id INTEGER NOT NULL REFERENCES attachment_archive (id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    part TEXT NOT NULL,
    name TEXT,
    mime_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    category INTEGER NOT NULL,
    search TEXT NOT NULL,
    PRIMARY KEY (archive_id, ordinal)
) STRICT;

-- A UID counts within its mailbox, a server's own id within the account.
CREATE TRIGGER attachment_archive_stored AFTER INSERT ON messages BEGIN
    DELETE FROM attachment_archive WHERE NEW.remote_id IS NULL
        AND mailbox_id = NEW.mailbox_id AND remote = CAST(NEW.uid AS TEXT);
    DELETE FROM attachment_archive WHERE NEW.remote_id IS NOT NULL
        AND account_id = (SELECT account_id FROM mailboxes WHERE id = NEW.mailbox_id)
        AND remote = NEW.remote_id;
END;

-- Pages of the list hold for one revision. `source` stays: there is nothing
-- to index.
CREATE TRIGGER attachment_archive_insert AFTER INSERT ON attachment_archive BEGIN
    UPDATE attachment_revision SET revision = revision + 1;
END;
CREATE TRIGGER attachment_archive_delete AFTER DELETE ON attachment_archive BEGIN
    UPDATE attachment_revision SET revision = revision + 1;
END;
