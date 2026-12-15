import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";

export const protocolPath = "crates/fluxmail-proto/src/protocol.rs";

// Entry points identify callers. The contracts describe only the named decisions.
export const features = [
  { id: "smtp-final-handoff", entries: ["Command.SendMessage", "Command.SendLater", "Command.SendWithUndo", "Command.SendReceipt", "Command.RespondToInvitation", "Command.RetryOutgoing"],
    contracts: ["Engine.Spec.smtp_final_reply_spec", "Engine.Spec.smtp_retry_spec"] },
  { id: "oauth-provider-identity-selection", entries: ["Command.Authorize", "Command.CompleteAuthorization", "Command.AuthorizeWithDeviceCode"],
    contracts: ["Engine.Spec.identity_claim_spec", "Engine.Spec.yandex_identity_spec", "Engine.Spec.identity_grant_composition_spec"] },
  { id: "renderable-resources", entries: ["Query.MessageBody", "Query.ReaderBody", "Query.RemoteHtml", "Query.QuotedDraft"],
    contracts: ["Engine.Spec.resource_action_spec", "Engine.Spec.css_resource_sequence_spec"] },
  { id: "verification-code", entries: ["Query.MessageBody", "Query.ReaderBody"],
    contracts: ["Engine.Spec.accept_code_spec"] },
  { id: "imap-snapshot-evidence", entries: ["Command.Sync"],
    contracts: ["Engine.Spec.imap_snapshot_mod_seq_spec", "Engine.Spec.imap_arrival_coverage_spec", "Engine.Spec.imap_snapshot_counts_spec"] },
  { id: "cancel-during-poll", entries: ["Command.CancelOutgoing", "Command.SendWithUndo"],
    contracts: ["Engine.Spec.cancel_spec", "Engine.Spec.poll_spec"] },
  { id: "keychain-compensation", entries: ["Command.ImportKey", "Command.ChangeKeyPassphrase", "Command.RevokeKey"],
    contracts: ["Engine.Spec.key_write_spec"] },
  { id: "migration-transaction", entries: ["Startup.OpenDatabase"], contracts: ["Storage.Spec.transaction_spec"] },
  { id: "saved-search-scope", entries: ["Command.RestoreBackup"],
    contracts: ["Engine.Spec.restored_scope_spec"] },
  { id: "backup-key-ownership", entries: ["Query.ExportBackup", "Command.RestoreBackup"],
    contracts: ["Engine.Spec.backup_key_spec"] },
  { id: "oauth-grant-identity", entries: ["Command.Authorize", "Command.CompleteAuthorization", "Command.AuthorizeWithDeviceCode"],
    contracts: ["Engine.Spec.grant_identity_spec"] },
  { id: "carddav-credential-origin", entries: ["Command.SyncContacts"],
    contracts: ["Engine.Spec.credential_origin_spec"] },
  { id: "outbox-delivery-recovery", entries: ["Query.Outbox", "Command.SendMessage", "Command.SendWithUndo", "Command.SendLater", "Command.SaveDraft", "Command.SendReceipt", "Command.RespondToInvitation", "Command.RetryOutgoing", "Event.OutboxChanged", "Event.MessageSent", "Event.DraftSaved"],
    contracts: ["Engine.Spec.outbox_delivery_spec", "Engine.Spec.outbox_retry_spec"] },
  { id: "backup-restore-safety", entries: ["Command.RestoreBackup"],
    contracts: ["Engine.Spec.backup_format_spec", "Engine.Spec.backup_identity_spec"] },
  { id: "imap-incremental-sync", entries: ["Command.Sync"],
    contracts: ["Engine.Spec.imap_epoch_spec", "Engine.Spec.imap_uid_progress_spec"] },
  { id: "unsubscribe-selection", entries: ["Query.UnsubscribeMethod", "Query.UnsubscribeMail", "Command.Unsubscribe", "Command.UnsubscribeConfirmed"],
    contracts: ["Engine.Spec.unsubscribe_spec", "Engine.Spec.eligible_list_url_spec"] },
  { id: "remote-image", entries: ["Query.RemoteHtml", "Query.MessageBody"],
    contracts: ["Engine.Spec.image_spec", "Engine.Spec.strip_spec", "Protocol.Spec.reader_sources_spec"] },
  { id: "mailbox-relocation", entries: ["Command.MoveMessages", "Command.CopyMessages"],
    contracts: ["Storage.Spec.isolation_spec"] },
  { id: "schema-migration", entries: ["Startup.OpenDatabase"], contracts: ["Storage.Spec.migration_spec"] },
  { id: "scheduled-release", entries: ["Command.SendLater"], contracts: ["Engine.Spec.release_spec"] },
  { id: "contact-recency", entries: ["Query.Contacts"], contracts: ["Engine.Spec.recency_spec"] },
  { id: "attachment-restrictions", entries: ["Query.Attachment"], contracts: [
    "Protocol.Spec.finding_spec", "Protocol.Spec.containment_spec", "Protocol.Spec.merge_spec",
    "Protocol.Spec.accumulate_spec",
  ] },
];

// Non-extractable effects must identify the assumption and an actual regression test.
type Boundary = { entry: string; assumption: string; crate: string; integration?: string; test: string };
const boundaries: Boundary[] = [
  { entry: "Command.SendMessage", assumption: "For DATA, BDAT LAST and BURL LAST, the socket and reply decoder yield either a complete SMTP reply or an error. Non-final codes and broken reply framing after transmitting the final transfer close the session and reach the outbox as an unconfirmed handoff.",
    crate: "fluxmail-smtp", test: "tests::transactions::nonfinal_and_malformed_replies_leave_the_handoff_unconfirmed" },
  { entry: "Command.SendMessage", assumption: "The server received the complete final transfer but reports only a continuation line. Interrupting the connection before the terminating line leaves acceptance unconfirmed for DATA, BDAT LAST and BURL LAST.",
    crate: "fluxmail-smtp", test: "tests::transactions::interrupting_a_final_multiline_reply_leaves_the_handoff_unconfirmed" },
  { entry: "Command.SendMessage", assumption: "A complete 554 response after BURL LAST reports a refused URL. DATA and BDAT LAST treat the same code as a message refusal. The eligible BURL fallback relies on an honest negative completion reply.",
    crate: "fluxmail-smtp", test: "tests::transactions::only_burl_can_fall_back_on_an_observed_554_at_handoff" },
  { entry: "Command.RetryOutgoing", assumption: "The outbox holds the durable BURL checkpoint after an unconfirmed send. Sync does not retransmit through BURL or fall back to the body before the user requests retry.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::burl::a_lost_burl_reply_keeps_the_stored_copy_and_the_retry_reuses_it" },
  { entry: "Command.Authorize", assumption: "The connector decodes provider responses. An asserted token email wins over a matching preferred username and configured UserInfo. An explicit negative or malformed claim prevents both fallbacks. The configured issuer can lie about control of an address. JWT signatures and claims such as audience are outside this check.",
    crate: "fluxmail-oauth", test: "tests::a_token_email_takes_precedence_and_a_rejected_claim_cannot_fall_back" },
  { entry: "Command.CompleteAuthorization", assumption: "A registered UserInfo endpoint receives the current access token only when the token response does not identify the grant. Decode boolean and legacy quoted verification flags, and withhold explicitly unverified or malformed claims.",
    crate: "fluxmail-oauth", test: "tests::a_custom_provider_without_an_id_token_reads_the_address_from_its_user_info_endpoint" },
  { entry: "Command.CompleteAuthorization", assumption: "The Yandex adapter trims and classifies returned addresses. A hint is only an input to matching the provider's list, so an unowned hint cannot replace the first usable listed address.",
    crate: "fluxmail-oauth", test: "tests::yandex_ignores_an_unowned_hint_and_filters_its_address_list" },
  { entry: "Command.CompleteAuthorization", assumption: "The configured Fastmail JMAP Session endpoint supplies a username. The adapter accepts an address-shaped username and leaves a grant without one unidentified.",
    crate: "fluxmail-oauth", test: "tests::a_fastmail_sign_in_reads_the_address_from_the_jmap_session" },
  { entry: "Command.AuthorizeWithDeviceCode", assumption: "The same token claim selection applies to approval received by polling. A negative claim yields no address and does not trigger UserInfo.",
    crate: "fluxmail-oauth", test: "tests::a_device_grant_with_an_unverified_email_stays_unidentified" },
  { entry: "Query.ReaderBody", assumption: "HTML entity decoding and the attribute and stylesheet parsers feed renderer resource surfaces into the shared policy. The body omits denied resources, retains local images and safe CSS, and reports recognized remote references.",
    crate: "fluxmail-engine", test: "engine::remote_content::tests::reader_html_only_exposes_consented_https_resource_surfaces" },
  { entry: "Query.RemoteHtml", assumption: "The single-view HTML retains HTTPS sources in image and background attributes and inline declarations. It still omits insecure sources, stylesheet loads and unapproved attributes.",
    crate: "fluxmail-engine", test: "engine::remote_content::tests::reader_html_only_exposes_consented_https_resource_surfaces" },
  { entry: "Query.MessageBody", assumption: "CSS resource recognition runs after invisible control removal in raw stylesheets and in HTML-entity-decoded attributes.",
    crate: "fluxmail-engine", test: "sanitize::tests::resource_classification_follows_invisible_control_removal" },
  { entry: "Query.MessageBody", assumption: "Message reads expose the recognized code from the message content.",
    crate: "fluxmail-engine", test: "engine::tests::verification_code_on_message_reads" },
  { entry: "Query.ReaderBody", assumption: "Reading the cached body exposes the recognized code.",
    crate: "fluxmail-engine", test: "engine::tests::verification_code_on_message_reads" },
  { entry: "Query.MessageBody", assumption: "The recognizer derives intent, body evidence and candidate scores from multilingual message text.",
    crate: "fluxmail-engine", test: "verification::tests::multilingual_codes" },
  { entry: "Query.RemoteHtml", assumption: "CSS declaration scanning surfaces all URL references in a declaration and rejects unsupported loading syntax and relative URLs before serialization.",
    crate: "fluxmail-engine", test: "sanitize::tests::allowed_css_drops_a_declaration_if_any_url_is_insecure_or_unrecognized" },
  { entry: "Query.QuotedDraft", assumption: "Forwarding inline uses stripped HTML before assembling the draft and omits remote images from the original message.",
    crate: "fluxmail-engine", test: "engine::quote::tests::an_inline_forward_quotes_the_message_with_its_files_and_a_clean_html_body" },
  { entry: "Command.Sync", assumption: "SELECT, STATUS and FETCH may observe different mailbox revisions. If STATUS reports a higher mod-sequence than SELECT, the engine falls back to a full flag fetch, keeps the old checkpoint, and records a later coherent response.",
    crate: "fluxmail-engine", test: "driver::imap::sync::tests::a_status_mod_sequence_ahead_of_select_does_not_commit_a_checkpoint" },
  { entry: "Command.Sync", assumption: "UNSEEN comes from STATUS and may lag SELECT and FETCH. A later change of UNSEEN alone prevents a skip, and the ordinary fast path resumes once the counts settle.",
    crate: "fluxmail-engine", test: "driver::imap::sync::tests::condstore_rechecks_unseen_even_when_the_mod_sequence_matches" },
  { entry: "Command.Sync", assumption: "An arrival FETCH may account for fewer messages than the selection's net growth. The engine preserves the arrival retry point and still applies expunges reported by the window reconciliation.",
    crate: "fluxmail-engine", test: "driver::imap::sync::tests::an_incomplete_nonempty_fetch_keeps_its_retry_point_and_applies_expunges" },
  { entry: "Command.CancelOutgoing", assumption: "The caller must re-read the same submission after the blocking poll, before deciding to cancel.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::undo::undo_request_during_status_poll_reaches_the_server" },
  { entry: "Command.CancelOutgoing", assumption: "A deleted entry cannot be submitted after the worker returns from capability discovery.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::undo::undo_cancels_while_jmap_capabilities_are_being_read" },
  { entry: "Command.CancelOutgoing", assumption: "A lost cancellation reply must retain the request through restart.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::undo::undo_restart_recovers_a_cancellation_whose_reply_was_lost" },
  { entry: "Command.ImportKey", assumption: "On compensation the secret service must write the previous value or remove the newly created slot.",
    crate: "fluxmail-engine", test: "engine::keys::tests::a_failed_metadata_write_restores_the_old_secret_or_removes_the_new_slot" },
  { entry: "Startup.OpenDatabase", assumption: "SQLite recovery must discard the uncommitted migration when the disk fills up.",
    crate: "fluxmail-store-sqlite", test: "migrate::tests::disk_full_before_commit_preserves_the_previous_schema_and_version_on_reopen" },
  { entry: "Command.RestoreBackup", assumption: "Resolve mailbox paths under the named account even when another account reuses the original IDs.",
    crate: "fluxmail-engine", test: "engine::backup::tests::scoped_searches_resolve_by_address_and_path_or_are_skipped" },
  { entry: "Command.RestoreBackup", assumption: "Missing key owners cannot silently grant account-wide access when restoring private material.",
    crate: "fluxmail-engine", test: "engine::backup::tests::an_unresolved_secret_key_owner_never_becomes_a_global_grant" },
  { entry: "Command.Authorize", assumption: "The authorizer provides the email asserted by the provider. The engine must reject an absent or different identity before storing the grant and permit the Gmail/Googlemail alias only for Google and the same local part.",
    crate: "fluxmail-engine", test: "engine::authorize::tests::a_loopback_grant_must_identify_the_account_before_the_engine_keeps_it" },
  { entry: "Command.CompleteAuthorization", assumption: "The authorizer validates a manually supplied redirect and supplies the grant. The engine caches access tokens by resource and persists the rotated refresh token across restarts.",
    crate: "fluxmail-engine", test: "engine::authorize::tests::oauth_grant_is_bound_to_resource_and_rotation_survives_restart" },
  { entry: "Command.AuthorizeWithDeviceCode", assumption: "The authorizer supplies device poll results and the provider identity. A failed poll or another person's approval must not leave a refresh token.",
    crate: "fluxmail-engine", test: "engine::authorize::tests::a_failed_poll_ends_the_device_sign_in_without_keeping_anything" },
  { entry: "Command.ConfigureAccount", assumption: "The secret store supplies the saved grant descriptor. A custom grant cannot reach the token refresher for a different client, token endpoint or built-in provider.",
    crate: "fluxmail-engine", test: "engine::authorize::tests::a_grant_of_another_client_or_server_is_not_used_for_a_custom_provider" },
  { entry: "Command.SyncContacts", assumption: "The CardDAV connector canonicalizes HTTP origins and enforces the decision before each request. A real cross-host redirect must yield a protocol error and no follow-up request or credential transmission.",
    crate: "fluxmail-carddav", test: "tests::a_redirect_to_another_host_is_not_followed" },
  { entry: "Command.SendMessage", assumption: "Restart supplies the durable phase. A recorded SMTP acceptance resumes filing without sending and an interrupted submission becomes a conflict.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::restart_resumes_an_accepted_copy_and_quarantines_an_interrupted_submission" },
  { entry: "Event.OutboxChanged", assumption: "A failed connection before SMTP submission is retryable. A lost reply to SMTP submission quarantines the entry until explicit retry.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::offline_login_failure_can_retry_but_lost_acceptance_never_retries_automatically" },
  { entry: "Command.RetryOutgoing", assumption: "When the SMTP adapter confirms submission and the IMAP adapter fails the Sent append, manual retry files the copy without contacting SMTP again.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::retry_after_a_failed_sent_copy_does_not_submit_again" },
  { entry: "Command.RetryOutgoing", assumption: "When the SMTP adapter loses a scheduled handoff reply, explicit retry preserves the schedule. A queued entry cannot be retried again.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::undo::retry_of_an_unconfirmed_scheduled_send_preserves_its_release_time" },
  { entry: "Command.RetryOutgoing", assumption: "A BURL submission with a lost reply reuses the stored Sent copy when the user retries it.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::burl::a_lost_burl_reply_keeps_the_stored_copy_and_the_retry_reuses_it" },
  { entry: "Command.RetryOutgoing", assumption: "SMTP recipient groups accepted before a later refusal are checkpointed. Explicit retry submits only recipients still recorded in the envelope.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::a_retry_after_a_failed_group_sends_only_the_recipients_not_yet_reached" },
  { entry: "Command.SendWithUndo", assumption: "The injected clock and durable local hold govern release across restart, including release at the deadline.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::undo::a_locally_held_undo_send_survives_a_restart_and_is_sent_once_after_its_deadline" },
  { entry: "Command.SendLater", assumption: "When the SMTP adapter reports an accepted irreversible hold, the deadline releases local Sent filing without resubmitting.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::undo::an_smtp_server_with_future_release_holds_the_message_and_it_cannot_be_canceled" },
  { entry: "Command.CancelOutgoing", assumption: "Canceling a durable local hold removes the entry before the worker can submit at its deadline.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::undo::a_locally_held_undo_send_can_be_canceled_after_a_restart" },
  { entry: "Command.SaveDraft", assumption: "The IMAP adapter may omit an appended UID. The engine finds and caches the replacement by Message-ID without submitting a draft.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::replaces_a_draft_after_success_and_recovers_appended_uid_without_uidplus" },
  { entry: "Query.ExportBackup", assumption: "Serialization uses stored account and folder settings rather than the password kept in the secret service. The exported file can restore settings into another engine whose secret service starts empty.",
    crate: "fluxmail-engine", test: "engine::backup::tests::a_backup_restores_into_another_engine_without_any_password" },
  { entry: "Command.RestoreBackup", assumption: "JSON decoding distinguishes a newer version from malformed data, and both refusals occur before stored accounts change.",
    crate: "fluxmail-engine", test: "engine::backup::tests::a_backup_of_a_higher_format_version_is_refused_and_changes_nothing" },
  { entry: "Event.BackupRestored", assumption: "Successful restore publishes counts, reports missing credentials and distinguishes newly added accounts from existing accounts on repeat restore.",
    crate: "fluxmail-engine", test: "engine::backup::tests::a_backup_restores_into_another_engine_without_any_password" },
  { entry: "Command.RestoreBackup", assumption: "Storage returns identities and mailboxes scoped to their account. Restore resolves the saved account address case-insensitively, preserves its matching local identity, and applies folder preferences only within that account even when another account has the same folder path.",
    crate: "fluxmail-engine", test: "engine::backup::tests::restore_keeps_existing_identities_and_matches_folders_within_the_named_account" },
  { entry: "Command.Sync", assumption: "The worker and MailSession deliver the refresh and report the selected mailbox epoch. A successful envelope fetch covers the extant UIDs requested unless a detectable inconsistent snapshot requires a retry.",
    crate: "fluxmail-engine", test: "engine::tests::a_sync_request_fetches_what_arrived" },
  { entry: "Command.Sync", assumption: "UIDVALIDITY comes from SELECT. Old STATUS data and QRESYNC state cannot seed a new epoch, even if SELECT omits UIDNEXT.",
    crate: "fluxmail-engine", test: "driver::imap::sync::tests::status_from_an_old_uid_epoch_cannot_seed_the_new_cursor" },
  { entry: "Command.Sync", assumption: "Within one epoch the server assigns increasing UIDs, even for an arrival expunged before FETCH. Stale snapshots cannot roll back a recorded UIDNEXT.",
    crate: "fluxmail-engine", test: "driver::imap::sync::tests::lagging_same_epoch_snapshots_do_not_move_uid_next_backward" },
  { entry: "Command.Sync", assumption: "A detectable empty arrival FETCH after mailbox growth must leave the snapshot unchanged so the next round can retry.",
    crate: "fluxmail-engine", test: "driver::imap::sync::tests::an_empty_fetch_after_growth_defers_status_and_retries_next_round" },
  { entry: "Command.Sync", assumption: "A network error after LIST-STATUS and before SELECT must leave the previous same-epoch cursor usable for retry.",
    crate: "fluxmail-engine", test: "driver::imap::sync::tests::a_failure_after_list_status_leaves_the_cursor_for_retry" },
  { entry: "Query.RemoteHtml", assumption: "Opening one view must leave both the stored sender list and the next render unchanged.",
    crate: "fluxmail-engine", test: "engine::remote_content::tests::one_view_does_not_grant_the_next_view_or_persist_a_sender_rule" },
  { entry: "Query.MessageBody", assumption: "The HTML parser must classify and replace remote images before rendering.",
    crate: "fluxmail-engine", test: "sanitize::tests::remote_images_become_placeholders_and_are_counted" },
  { entry: "Query.UnsubscribeMail", assumption: "The original headers supply the exact mail alternative; a blocked POST must not send that mail without separate confirmation.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::unsubscribe::blocked_post_needs_separate_consent_for_the_original_mail_alternative" },
  { entry: "Command.Unsubscribe", assumption: "Invalid signatures fall back to an offered mail address or require manual navigation.",
    crate: "fluxmail-engine", test: "engine::outgoing::tests::unsubscribe::a_one_click_list_whose_signature_does_not_cover_it_falls_back_to_what_else_it_offers" },
  { entry: "Command.MoveMessages", assumption: "Source and destination owners come from the transaction, including when settling a move.",
    crate: "fluxmail-store-sqlite", integration: "storage",
    test: "foreign_mailboxes_cannot_receive_copies_or_settle_moves_even_on_uid_collision" },
  { entry: "Startup.OpenDatabase", assumption: "The schema version must be read before modifying a newer database.",
    crate: "fluxmail-store-sqlite", test: "migrate::tests::a_database_from_a_newer_build_is_refused_untouched" },
  { entry: "Startup.OpenDatabase", assumption: "SQLite must roll back the failed step together with its version and retain the backup.",
    crate: "fluxmail-store-sqlite", test: "migrate::tests::a_failing_step_rolls_back_with_its_version_and_leaves_the_backup" },
  {
    entry: "Command.UnsubscribeConfirmed",
    assumption: "The verifier supplies a DKIM verdict. Delivery must use the method and recipients approved by the user.",
    crate: "fluxmail-engine",
    test: "engine::outgoing::tests::unsubscribe::a_confirmed_post_cannot_turn_into_mail_or_add_a_recipient",
  },
];

// Protocol enums use Rust unit, tuple and record variants. Split only at top-level
// commas and reject unknown syntax instead of silently skipping a new operation.
export function operations(text: string) {
  const names = new Set<string>();
  for (const type of ["Query", "Command", "Event"]) {
    const body = new RegExp(`^pub enum ${type}\\s*\\{([\\s\\S]*?)^\\}`, "m").exec(text)?.[1];
    if (!body) throw Error(`无法读取协议枚举 ${type}`);
    const source = body.replace(/\/\/[^\n]*/g, "");
    let depth = 0, start = 0;
    for (let i = 0; i <= source.length; i++) {
      const c = source[i] ?? ",";
      if ("({[<".includes(c)) depth++;
      if (")}]>".includes(c)) depth--;
      if (c !== "," || depth !== 0) continue;
      const variant = source.slice(start, i).trim();
      start = i + 1;
      if (!variant) continue;
      const name = /^([A-Za-z_]\w*)\s*(?:[({]|$)/.exec(variant)?.[1];
      if (!name || names.has(`${type}.${name}`)) throw Error(`请核对协议变体 ${type}: ${variant}`);
      names.add(`${type}.${name}`);
    }
    if (depth !== 0) throw Error(`无法识别 ${type} 变体边界`);
  }
  return names;
}

export function checkFeatures(previous?: string, source = readFileSync(protocolPath, "utf8")) {
  const current = operations(source);
  current.add("Startup.OpenDatabase");
  const registered = new Set<string>();
  const contracts = new Set<string>();
  for (const { id, entries, contracts: specs } of features) {
    if (!specs.length || !entries.length) throw Error(`${id} 缺少入口或规格`);
    for (const spec of specs) {
      if (contracts.has(spec)) throw Error(`重复登记规格 ${spec}`);
      contracts.add(spec);
    }
    for (const entry of entries) registered.add(entry);
  }
  for (const { entry, assumption, crate, test } of boundaries) {
    if (!assumption.trim() || !/^[\w-]+$/.test(crate) || !/^\w+(?:::\w+)*$/.test(test)) {
      throw Error(`${entry} 缺少运行时假设或回归测试 ${crate}:${test}`);
    }
    registered.add(entry);
  }
  for (const entry of registered) if (!current.has(entry)) throw Error(`登记的协议入口已删除 ${entry}`);
  if (previous !== undefined) {
    const before = operations(previous);
    const missing = [...current].filter(entry => !before.has(entry) && !registered.has(entry));
    if (missing.length) throw Error(`新协议入口缺少契约或运行时边界: ${missing.join(", ")}`);
  }
  return contracts;
}

export function requireTestResults(output: string, tests: Set<string>) {
  // libtest returns success even with zero matches or only ignored tests.
  const results = new Set(output.split(/\r?\n/));
  for (const test of tests) {
    if (!results.has(`test ${test} ... ok`)) throw Error(`边界测试未通过或未执行 ${test}`);
  }
}

export function verifyBoundaries() {
  const groups = new Map<string, { args: string[]; tests: Set<string> }>();
  for (const { crate, integration, test } of boundaries) {
    const key = `${crate}:${integration ?? ""}`;
    if (!groups.has(key)) {
      const args = ["-p", crate, ...(integration ? ["--test", integration] : ["--lib"])];
      groups.set(key, { args, tests: new Set() });
    }
    groups.get(key)!.tests.add(test);
  }
  for (const { args, tests } of groups.values()) {
    const output = execFileSync("cargo", ["test", "--locked", ...args, "--",
      "--exact", "--format", "pretty", "--color", "never", ...tests],
      { encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] });
    console.log(output);
    requireTestResults(output, tests);
  }
}
