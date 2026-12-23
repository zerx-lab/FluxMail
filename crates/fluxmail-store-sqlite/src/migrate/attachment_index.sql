-- `revision` moves with every visible change and also numbers generations and
-- parse tokens: discarding metadata, even deleting and recreating a row, can
-- never revive an earlier one. `source` moves only when messages changed in a
-- way that may need indexing, never when the index itself is filled.
CREATE TABLE attachment_revision (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    source INTEGER NOT NULL,
    revision INTEGER NOT NULL
) STRICT;
INSERT INTO attachment_revision VALUES (1, 1, 1);

-- `generation` names the MIME source the files were listed from, `token` what
-- was known of it when it was parsed: a body stored for a listed message only
-- renews the token. `listed` says the files are those of this generation,
-- also while the row waits to be parsed again. `legacy_imap` asks for the
-- message's structure although its listing told of no files.
CREATE TABLE attachment_index (
    message_id INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
    account_id INTEGER NOT NULL,
    date INTEGER NOT NULL,
    copy_key TEXT,
    generation INTEGER NOT NULL,
    token INTEGER NOT NULL,
    pending INTEGER NOT NULL,
    listed INTEGER NOT NULL,
    legacy_imap INTEGER NOT NULL,
    eligible INTEGER NOT NULL,
    incomplete INTEGER NOT NULL,
    refused INTEGER NOT NULL,
    context TEXT NOT NULL,
    file_count INTEGER NOT NULL
) STRICT;
CREATE TABLE attachment_files (
    message_id INTEGER NOT NULL REFERENCES attachment_index (message_id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    part TEXT NOT NULL,
    name TEXT,
    mime_type TEXT NOT NULL,
    size INTEGER NOT NULL,
    content_id TEXT,
    inline INTEGER NOT NULL,
    local INTEGER NOT NULL,
    category INTEGER NOT NULL,
    search TEXT NOT NULL,
    PRIMARY KEY (message_id, ordinal)
) STRICT;

-- Include even hidden copies and negative hints: a visible copy without
-- attachments still outranks All Mail, as in the Everything view. Distinct
-- prefixes keep remote ids separate from IMAP EMAILIDs.
CREATE VIEW attachment_sources AS
SELECT m.id AS message_id, b.account_id, m.date,
       CASE WHEN m.remote_id IS NOT NULL THEN 'r' || m.remote_id ELSE 'e' || m.email_id END AS copy_key,
       r.revision AS generation, r.revision AS token, 1 AS pending, 0 AS listed, 0 AS legacy_imap,
       0 AS eligible, 0 AS incomplete, 0 AS refused, '' AS context, 0 AS file_count
FROM messages m JOIN mailboxes b ON b.id = m.mailbox_id
JOIN attachment_revision r ON r.id = 1;
INSERT INTO attachment_index SELECT * FROM attachment_sources;
-- Pre-index IMAP listings sometimes missed attached messages and did not
-- save the tree. Recheck those older hints in the normal bounded queue
-- without changing search flags or probing future negative listings.
UPDATE attachment_index SET legacy_imap = 1
WHERE account_id IN (SELECT id FROM accounts WHERE json_extract(settings, '$.protocol') = 'imap')
  AND message_id IN (SELECT id FROM messages WHERE has_attachments = 0)
  AND NOT EXISTS (SELECT 1 FROM message_structures s WHERE s.message_id = attachment_index.message_id);
CREATE INDEX attachment_copies ON attachment_index (account_id, copy_key) WHERE copy_key IS NOT NULL;

-- Match views::view_sql(Everything), then apply the attachment hint. A
-- cached structure may contain an encapsulated message missed by old builds.
CREATE VIEW attachment_visibility AS
SELECT a.message_id,
       (a.legacy_imap = 1 OR m.has_attachments IS NOT 0 OR EXISTS (
           SELECT 1 FROM message_structures s WHERE s.message_id = a.message_id
       )) AND m.snoozed_until IS NULL AND b.role NOT IN ('junk', 'trash')
       AND (a.copy_key IS NULL OR NOT EXISTS (
           SELECT 1 FROM attachment_index t
           JOIN messages twin ON twin.id = t.message_id
           JOIN mailboxes tb ON tb.id = twin.mailbox_id
           WHERE t.account_id = a.account_id AND t.copy_key = a.copy_key
             AND twin.draft = m.draft AND twin.snoozed_until IS NULL
             AND tb.role NOT IN ('junk', 'trash')
             AND (tb.role = 'all', twin.id) < (b.role = 'all', m.id)
       )) AS visible
FROM attachment_index a JOIN messages m ON m.id = a.message_id
JOIN mailboxes b ON b.id = m.mailbox_id;
UPDATE attachment_index SET eligible = (
    SELECT visible FROM attachment_visibility WHERE message_id = attachment_index.message_id
);
CREATE INDEX attachment_pending ON attachment_index (date, message_id) WHERE pending = 1 AND eligible = 1;
CREATE INDEX attachment_pending_account ON attachment_index (account_id, date, message_id) WHERE pending = 1 AND eligible = 1;
CREATE INDEX attachment_incomplete ON attachment_index (account_id) WHERE incomplete = 1 AND eligible = 1;
CREATE INDEX attachment_refused ON attachment_index (account_id) WHERE refused = 1;
CREATE INDEX attachment_ready ON attachment_index (date DESC, message_id DESC, file_count)
    WHERE eligible = 1 AND pending = 0 AND file_count > 0;
CREATE INDEX attachment_ready_account ON attachment_index (account_id, date DESC, message_id DESC, file_count)
    WHERE eligible = 1 AND pending = 0 AND file_count > 0;

-- Changes to one copy may hide or reveal another copy. Only the old and
-- new families need re-evaluation; every copy keeps its parsed files.
CREATE TRIGGER attachment_copy_insert AFTER INSERT ON attachment_index BEGIN
    UPDATE attachment_index SET eligible = (
        SELECT visible FROM attachment_visibility WHERE message_id = attachment_index.message_id
    ) WHERE message_id = NEW.message_id OR (account_id = NEW.account_id AND copy_key = NEW.copy_key);
END;
CREATE TRIGGER attachment_copy_delete AFTER DELETE ON attachment_index WHEN OLD.copy_key IS NOT NULL BEGIN
    -- During a cascading mailbox delete the other copies may have lost
    -- their mailbox already; they are no longer visible.
    UPDATE attachment_index SET eligible = coalesce((
        SELECT visible FROM attachment_visibility WHERE message_id = attachment_index.message_id
    ), 0) WHERE account_id = OLD.account_id AND copy_key = OLD.copy_key;
END;

CREATE TRIGGER attachment_message_insert AFTER INSERT ON messages BEGIN
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    INSERT INTO attachment_index SELECT * FROM attachment_sources WHERE message_id = NEW.id;
END;
CREATE TRIGGER attachment_message_delete AFTER DELETE ON messages BEGIN
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
END;

-- Where a message is shown, and which of its copies: never what it holds.
CREATE TRIGGER attachment_message_rank AFTER UPDATE OF mailbox_id, remote_id, email_id,
    draft, snoozed_until, has_attachments, date ON messages
WHEN OLD.mailbox_id IS NOT NEW.mailbox_id OR OLD.remote_id IS NOT NEW.remote_id
  OR OLD.email_id IS NOT NEW.email_id OR OLD.draft IS NOT NEW.draft
  OR OLD.snoozed_until IS NOT NEW.snoozed_until
  OR OLD.has_attachments IS NOT NEW.has_attachments OR OLD.date IS NOT NEW.date
BEGIN
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    UPDATE attachment_index SET (account_id, date, copy_key) =
        (SELECT account_id, date, copy_key FROM attachment_sources WHERE message_id = NEW.id)
        WHERE message_id = NEW.id;
    UPDATE attachment_index SET eligible = (
        SELECT visible FROM attachment_visibility WHERE message_id = NEW.id
    ) WHERE message_id = NEW.id;
    UPDATE attachment_index SET eligible = (
        SELECT visible FROM attachment_visibility WHERE message_id = attachment_index.message_id
    ) WHERE (account_id, copy_key) IN (
        SELECT account_id, copy_key FROM attachment_index WHERE message_id = NEW.id
        UNION ALL
        SELECT account_id, CASE WHEN OLD.remote_id IS NOT NULL THEN 'r' || OLD.remote_id ELSE 'e' || OLD.email_id END
        FROM mailboxes WHERE id = OLD.mailbox_id
    ) AND copy_key IS NOT NULL;
END;
-- The folded search context is written by the store (SQLite folds ASCII only).
CREATE TRIGGER attachment_message_context AFTER UPDATE OF subject, sender, recipients, cc ON messages
WHEN OLD.subject IS NOT NEW.subject OR OLD.sender IS NOT NEW.sender
  OR OLD.recipients IS NOT NEW.recipients OR OLD.cc IS NOT NEW.cc
BEGIN
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
END;
-- A move gives the same message another place, and its server's answer
-- (`pending`) another uid or remote id. A settled row that changes either
-- without moving names another message: nothing cached describes that one.
CREATE TRIGGER attachment_message_source AFTER UPDATE OF uid, remote_id, email_id, size ON messages
WHEN OLD.size IS NOT NEW.size
  OR (OLD.email_id IS NOT NULL AND NEW.email_id IS NOT NULL AND OLD.email_id <> NEW.email_id)
  OR (OLD.pending = 0 AND NEW.pending = 0 AND OLD.mailbox_id = NEW.mailbox_id
      AND ((OLD.remote_id IS NOT NULL AND OLD.remote_id IS NOT NEW.remote_id)
           OR (OLD.remote_id IS NULL AND NEW.remote_id IS NULL AND OLD.uid <> NEW.uid)))
BEGIN
    DELETE FROM message_parts WHERE message_id = NEW.id;
    DELETE FROM message_structures WHERE message_id = NEW.id;
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    UPDATE attachment_index SET generation = (SELECT revision FROM attachment_revision) WHERE message_id = NEW.id;
END;
CREATE TRIGGER attachment_mailbox_update AFTER UPDATE OF role, account_id ON mailboxes
WHEN OLD.role IS NOT NEW.role OR OLD.account_id IS NOT NEW.account_id
BEGIN
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    UPDATE attachment_index SET account_id = NEW.account_id
        WHERE message_id IN (SELECT id FROM messages WHERE mailbox_id = NEW.id);
    UPDATE attachment_index SET eligible = (
        SELECT visible FROM attachment_visibility WHERE message_id = attachment_index.message_id
    ) WHERE message_id IN (SELECT id FROM messages WHERE mailbox_id = NEW.id);
    UPDATE attachment_index SET eligible = (
        SELECT visible FROM attachment_visibility WHERE message_id = attachment_index.message_id
    ) WHERE account_id IN (OLD.account_id, NEW.account_id) AND copy_key IN (
        SELECT copy_key FROM attachment_index WHERE message_id IN (
            SELECT id FROM messages WHERE mailbox_id = NEW.id
        )
    );
END;

-- Another MIME source: nothing listed or parsed before holds.
CREATE TRIGGER attachment_invalidate AFTER UPDATE OF generation ON attachment_index BEGIN
    DELETE FROM attachment_files WHERE message_id = NEW.message_id;
    UPDATE attachment_index SET token = NEW.generation, pending = 1, listed = 0, incomplete = 0,
        refused = 0, context = '', file_count = 0,
        eligible = (SELECT visible FROM attachment_visibility WHERE message_id = NEW.message_id)
        WHERE message_id = NEW.message_id;
END;

-- Body and structure mutations affect only the message itself, never its
-- ranking among copies. A first body or structure tells more of the same
-- source: the files listed stay to be compared with what it holds.
CREATE TRIGGER attachment_body_insert AFTER INSERT ON message_bodies BEGIN
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    UPDATE attachment_index SET token = (SELECT revision FROM attachment_revision), pending = 1,
        incomplete = 0, refused = 0 WHERE message_id = NEW.message_id;
END;
CREATE TRIGGER attachment_body_update AFTER UPDATE OF raw ON message_bodies
WHEN OLD.raw IS NOT NEW.raw BEGIN
    -- Part numbers are only meaningful within this exact MIME source.
    DELETE FROM message_parts WHERE message_id = NEW.message_id;
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    UPDATE attachment_index SET generation = (SELECT revision FROM attachment_revision) WHERE message_id = NEW.message_id;
END;
-- Ignore cascades after the parent has gone.
CREATE TRIGGER attachment_body_delete AFTER DELETE ON message_bodies
WHEN EXISTS (SELECT 1 FROM messages WHERE id = OLD.message_id) BEGIN
    DELETE FROM message_parts WHERE message_id = OLD.message_id;
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    UPDATE attachment_index SET generation = (SELECT revision FROM attachment_revision) WHERE message_id = OLD.message_id;
END;
-- The index asks for the structures of waiting messages itself, so storing
-- one is no news to it, unless it makes a settled or hidden row wait. A
-- whole body says more than its structure and is not parsed again for it.
CREATE TRIGGER attachment_tree_insert AFTER INSERT ON message_structures BEGIN
    UPDATE attachment_revision SET revision = revision + 1, source = source + EXISTS (
        SELECT 1 FROM attachment_index a JOIN attachment_visibility v ON v.message_id = a.message_id
        WHERE a.message_id = NEW.message_id AND v.visible AND (a.eligible = 0 OR (
            a.pending = 0 AND NOT EXISTS (SELECT 1 FROM message_bodies WHERE message_id = NEW.message_id)
        ))
    );
    UPDATE attachment_index SET eligible = (
        SELECT visible FROM attachment_visibility WHERE message_id = NEW.message_id
    ) WHERE message_id = NEW.message_id;
    UPDATE attachment_index SET token = (SELECT revision FROM attachment_revision), pending = 1,
        incomplete = 0, refused = 0 WHERE message_id = NEW.message_id
          AND NOT EXISTS (SELECT 1 FROM message_bodies WHERE message_id = NEW.message_id);
END;
CREATE TRIGGER attachment_tree_update AFTER UPDATE OF structure ON message_structures
WHEN OLD.structure IS NOT NEW.structure
 AND NOT EXISTS (SELECT 1 FROM message_bodies WHERE message_id = NEW.message_id) BEGIN
    DELETE FROM message_parts WHERE message_id = NEW.message_id;
    UPDATE attachment_revision SET source = source + 1, revision = revision + 1;
    UPDATE attachment_index SET generation = (SELECT revision FROM attachment_revision) WHERE message_id = NEW.message_id;
END;
CREATE TRIGGER attachment_tree_delete AFTER DELETE ON message_structures
WHEN EXISTS (SELECT 1 FROM messages WHERE id = OLD.message_id) BEGIN
    UPDATE attachment_revision SET revision = revision + 1;
    UPDATE attachment_index SET eligible = (
        SELECT visible FROM attachment_visibility WHERE message_id = OLD.message_id
    ) WHERE message_id = OLD.message_id;
END;

-- Cache availability and actual sizes are live joins, not parsed metadata.
CREATE TRIGGER attachment_cache_insert AFTER INSERT ON message_parts BEGIN
    UPDATE attachment_revision SET revision = revision + 1;
END;
CREATE TRIGGER attachment_cache_update AFTER UPDATE OF data ON message_parts BEGIN
    UPDATE attachment_revision SET revision = revision + 1;
END;
CREATE TRIGGER attachment_cache_delete AFTER DELETE ON message_parts BEGIN
    UPDATE attachment_revision SET revision = revision + 1;
END;
