-- The files of messages that are only on the server. Such a message has no
-- row in `messages`: that would bring its body, its search text and its place
-- in the lists along. A row here goes once the message is stored.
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
    files TEXT NOT NULL,
    file_count INTEGER NOT NULL,
    UNIQUE (mailbox_id, remote)
) STRICT;
CREATE INDEX attachment_archive_date ON attachment_archive (account_id, date DESC, id DESC);
CREATE INDEX attachment_archive_remote ON attachment_archive (account_id, remote);

-- A UID counts within its mailbox, a server's own id within the account.
CREATE TRIGGER attachment_archive_stored AFTER INSERT ON messages BEGIN
    DELETE FROM attachment_archive WHERE NEW.remote_id IS NULL
        AND mailbox_id = NEW.mailbox_id AND remote = CAST(NEW.uid AS TEXT);
    DELETE FROM attachment_archive WHERE NEW.remote_id IS NOT NULL
        AND account_id = (SELECT account_id FROM mailboxes WHERE id = NEW.mailbox_id)
        AND remote = NEW.remote_id;
END;

-- How far each mailbox was looked through. `epoch` is what `position` holds
-- for: the UIDVALIDITY of an IMAP mailbox. With another one the look starts
-- over.
CREATE TABLE attachment_coverage (
    mailbox_id INTEGER PRIMARY KEY REFERENCES mailboxes (id) ON DELETE CASCADE,
    epoch TEXT NOT NULL,
    position TEXT,
    examined INTEGER NOT NULL,
    missed INTEGER NOT NULL,
    total INTEGER,
    oldest INTEGER,
    complete INTEGER NOT NULL
) STRICT;
