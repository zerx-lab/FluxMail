<div align="center">

<img src="assets/icon/square.png" width="112" alt="FluxMail icon">

# FluxMail

**A native mail client for every platform: one Rust engine, one protocol, no web view in the shell.**

[![Rust 2024](https://img.shields.io/badge/Rust-2024-dea584?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org)
![NSH 0.11](https://img.shields.io/badge/NSH-0.11-3b5bdb?style=flat-square)
[![Platforms](https://img.shields.io/badge/macOS%20%C2%B7%20Windows%20%C2%B7%20Linux%20%C2%B7%20Android%20%C2%B7%20iOS-native-1f2937?style=flat-square)](#platforms)
![Status](https://img.shields.io/badge/status-early%20development-f59f00?style=flat-square)

English · [简体中文](README.zh-CN.md)

[Features](#features) · [Quick start](#quick-start) · [Architecture](#architecture) · [Configuration](#configuration) · [MCP server](#mcp-server) · [Extending](#extending-the-ui) · [Development](#development)

<br>

<img src="assets/providers/gmail.svg" height="26" alt="Gmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/outlook.svg" height="26" alt="Outlook">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/icloud.svg" height="26" alt="iCloud">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/yahoo.svg" height="26" alt="Yahoo">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/fastmail.svg" height="26" alt="Fastmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/proton.svg" height="26" alt="Proton">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/qq.svg" height="26" alt="QQ Mail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/netease.svg" height="26" alt="NetEase">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/foxmail.svg" height="26" alt="Foxmail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/aliyun.svg" height="26" alt="Aliyun Mail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/sina.svg" height="26" alt="Sina Mail">&nbsp;&nbsp;&nbsp;
<img src="assets/providers/sohu.svg" height="26" alt="Sohu Mail">

<sub>Built-in presets, plus autoconfig, DNS SRV/MX and Autodiscover for everything else.</sub>

</div>

<br>

## Features

<table>
<tr>
<td width="50%" valign="top">

### Every mail protocol
IMAP, POP3, JMAP, Gmail REST and Microsoft Graph, with SMTP or native submission. Push where the server offers it, incremental sync everywhere.

</td>
<td width="50%" valign="top">

### Sign in once
Type an address; discovery finds the servers. OAuth for Google, Microsoft and Yahoo, device-code sign-in for Microsoft. Secrets live in the system keychain; with settings sync on, FluxMail's server keeps the Gmail and Outlook sign-ins, encrypted, for your other devices.

</td>
</tr>
<tr>
<td valign="top">

### Private by default
Scripts and tracking pixels blocked, remote images on request. DKIM, SPF, DMARC, ARC and BIMI checks. One-click unsubscribe only after verifying the signature. Official builds may send an anonymous usage report once a day (random number, system, architecture, version); turn it off in Settings. With a FluxMail account you can choose to sync mail settings: no passwords or messages, stored encrypted, viewable by the administrator.

</td>
<td valign="top">

### End-to-end encryption
OpenPGP (PGP/MIME, Autocrypt, WKS) and S/MIME with LDAP certificate lookup, in pure Rust.

</td>
</tr>
<tr>
<td valign="top">

### Send with control
Undo send, send later (held by the server when it can), templates, signatures and identities. Server-side rules and auto-reply through Sieve or the provider's API.

</td>
<td valign="top">

### Organized inbox
Conversations, full-text search, saved searches and a local spam filter that learns from you. Pin, set aside or mute mail, screen new senders, group by category, sender or domain, and choose who may notify you.
Search Attachment Center by filename, contact or subject. Previously indexed attachments remain searchable offline. Refresh to retry missing details, or choose Get details to download the remaining messages and complete the list. Check older mail looks through messages that are still only on the server and adds their files to the same list, keeping just names and sizes; stop at any time and continue later without repeating what was checked. A message is fetched when you preview, open or save one of its files. POP3 accounts do not offer this. Expand related files from the same message, preview them together, open the original email or save a selection on desktop. Drag the mouse across files to select them; hold Ctrl or Cmd to add to the selection. Large selections of files that require confirmation are reviewed in batches.

Use the filters or combine terms such as `report type:pdf size:>10MB from:Ada to:Sam after:2026-01-01 is:local`. Recent shows the last 50 files used on this device. Clearing that history leaves the messages and files alone.

**To find the same supplier’s invoices each month**, enter `invoice from:Acme type:pdf`, choose **Last 30 days**, then open the bookmark button **Saved filters** and give the filter a name. Apply it again in Attachment Center when composing from the same source. The date window moves with today. Each account and **All accounts** hold up to 20 filters separately. Search terms and addresses stay on this device. Saving a filter doesn’t save selections or download files.

Preview files in received mail, in Attachment Center and, before sending, in Compose: PDF and OFD, Microsoft Office including the older `.doc`, `.xls` and `.ppt`, OpenDocument, RTF, images including TIFF and Photoshop, audio, video, mail (`.eml`, `.msg`), calendars, contacts, text and code, and ZIP, 7z, RAR and TAR archives. Older Office files, presentations and RTF show their text, not their layout.

In Compose, choose Attachment Center from the attachment menu to reuse files. Or select files in Attachment Center and start a blank email containing just those attachments. Check the sending identity when copying across accounts. Nothing is sent automatically. The sending server sets the message size limit, including encoding. If the limit is unknown, a warning for large messages lets you decide whether to continue.

Cached files can be evicted automatically. Choose **Keep offline** to prevent that, or release the file to let the cache manage it again. Stop ends the remaining downloads. Offline files belong to their messages: removing the account, deleting or replacing the original message, or the mail server rebuilding its folder can remove them. Save a separate copy for an independent backup.

</td>
</tr>
<tr>
<td valign="top">

### Contacts everywhere
CardDAV, JMAP Contacts, Google People and Outlook contacts, kept in sync both ways.

</td>
<td valign="top">

### Your data, portable
Export selected messages, folders or accounts to mbox or Maildir, narrowed by date, sender, status or attachments, including mail that is still only on the server; import mbox, eml or Maildir. Backups carry settings, rules and contacts, and private keys only if you ask, under a passphrase. Never passwords or tokens.

</td>
</tr>
</table>

The sender's HTML stays intact: no theme painted over the message, wide layouts scale to fit. Light, dark and system themes with accent palettes, native window glass on macOS and Windows 11, frosted menus and notices on phones, English and 简体中文, and every action reachable from the keyboard.

## Everyday mail tasks

Open **Advanced search** or **Mail organizer** beside the search box in the message list. You can also press `⌘K` or `Ctrl+K` in the list and type **Advanced search**, **Follow-up**, **Subscriptions**, **Storage** or **Receipts**. The organizer starts with the account scope of the list. Batch actions affect selected items on the current page.

| When you need to… | What to do |
|---|---|
| Check why older mail is missing | Open **Local mail and sync history** in Settings → Accounts. Check the account’s last successful sync, stored originals and indexed bodies. For each folder with older mail on the server, load up to 50 more messages at a time. |
| Check a quiet inbox | When sync has a problem, a line above the list offers **Retry** or **Account** for a single mailbox, or **Review accounts** for several. A rate-limited mailbox shows the reason or the next retry time. |
| Read mail on a trip | In Advanced search set **Original on this device** to **Needs download**. Select messages and choose **Offline reading…**, or check a folder in batches of up to 50 missing originals from synced mail. Review the size, then stop, resume or retry without marking mail as read. **Use less data** skips unknown sizes and estimates over 10 MB. If a whole batch is skipped, choose **Check next small messages**. On Wi-Fi, return to **Check all sizes**. |
| Find a contract from a particular month | Combine addresses, dates, body text, filenames, media types and tags in Advanced search. If you remember when you filed it, use Date filed in folder. If the server omits that time, the search uses the received date, then the message date. Counts show local copies, indexed bodies and any missing history. |
| Find older mail that may not have synced | In Advanced search choose a single account, check the address and enable **Also search this mail server** before submitting. This sends your terms and filters to that server for this search and may download matching headers. Ordinary typing and new smart folders stay local. POP3, tags, original download status, attachment names and file types support local search only. |
| Lose the connection during a server search | Keep paging through local results. A timeout stops queued searches and skips remaining folders. The server may already have received your terms. Once online, choose **Try again** to start at the first page. If the mailbox or server changed, confirm the account again in Advanced search. |
| Review unread mail each week | Choose Last 7 days and Unread only, then name and save the smart folder. The window updates each time you open it. You can also choose the last 24 hours, the last 30 days or mail older than 90 days. |
| Follow up with a supplier | Choose **Edit follow-up** to add notes, due dates and reminders. Filter by due date, move several deadlines together and undo changes. Local edits leave reply reminders and server dates intact. FluxMail rechecks messages and notes before exporting CSV on desktop or copying on a phone. It catches up on outstanding reminders at launch and combines task and reply alerts for the same message and time. |
| Reduce marketing mail | In **Subscriptions**, filter by unread mail, one-click options or lists needing manual review. Returning keeps your page and selection. Confirm verified one-click requests and review web or email methods individually. Batches skip accepted requests by mailbox, sender and list even after the message is gone. Check **Mail after request** to review new issues. Removing the account clears its local request history. |
| Free up space | In **Storage**, select an account. Use **Custom filters…** to find subscription mail with attachments older than 90 days and at least 10 MB. Only eligible read messages appear. Stars, follow-ups and offline files protect the same server message across labels. Check subjects and estimated sizes before moving mail to Trash, with Undo. Cache cleanup asks separately and covers every folder in the selected account, or all accounts if selected. Originals and offline-kept files stay. |
| File expenses | **Receipts** suggests messages by subject or indexed filename. Recording or ignoring a receipt prevents repeat suggestions under other labels of that account. You can also register any message. Filter by month, review totals by currency and update statuses together. Restoring ignored receipts checks for repeated numbers in the batch and across months in the same account. Export selected rows as CSV on desktop or confirm copying them on a phone. |
| Avoid duplicate attachments | In Attachment Center, select several files and compare their contents. Pick one per identical group to keep selected. Originals and unverified selections stay intact. Comparison uses only locally readable data. |
| Find a contract number in several files | Choose **Organize selected files** → **Find in selected files…**. Review excerpts, then **Select matches only**. This uses local preview text, which may be partial. It skips downloads and OCR and lists unchecked files separately. Search up to 128 files of up to 8 MB each, with a 128 MB read limit including original messages. |
| Repeat a routine | In **Quick actions**, combine read, star, pin and tag changes with archiving, snoozing or moving to a specific folder. Run manually and undo if needed. Select the destination again if its account or path changes. |
| Send a notice to clients | Move visible recipients to Bcc, with Undo. Check attachments, addresses and the sending account. For mail held by a server, editing becomes available after the server confirms cancellation. If that takes too long, check the outbox before sending again. |
| Follow up from an old alias | If FluxMail can’t identify the sender of a message in Sent, open it, choose your sending address and fill in the recipients. When changing outgoing or draft servers, review the new host and affected outbox entries. Check again if the queue changes during confirmation. |
| Clean up contacts | Open **Shared email addresses** to compare cards using the same address in a single address book. Choose which to keep. When importing vCards, conflicting cards with the same ID keep local edits by default. |
| Schedule a meeting | Create a local event linked to a message, or choose **Use as template** on one occurrence. The new event is independent and sends no invitations. **Find a time** checks visible calendars for openings within your chosen hours and duration, with optional weekends. Check the original time zone, search by year and snooze reminders until before the meeting ends. Phones offer Agenda and Day. |
| Miss one meeting in a series | Open the date in Calendar and choose **This meeting only** or **Entire series**. If the date cannot be identified, review the scope on the original invitation. Both views show queued or failed replies. Cancel or change a reply while it is still unsent. Attendance updates once the sending server accepts it. If delivery is uncertain, check the outbox before retrying. |
| Move a calendar | Review new, duplicate and skipped events before importing an `.ics` file of up to 8 MiB. A regular import keeps existing UIDs. To review revisions, choose **Import or update a schedule…** and reuse the source name. Events are matched by UID within that source and calendar. Choose changes individually. Personal reminders and events missing from the new file are kept. Desktop users can export an event, a series or a local calendar. |

**After archiving or moving on another device**, FluxMail moves local follow-ups, receipts and reminders to a remaining copy on this device with the same account and server message ID. Without one, it keeps them and attaches them to a copy of the message once it syncs, matched by Message-ID, sender and time, also after the server renames or rebuilds a folder. A message without a Message-ID cannot be matched this way. If labels held different versions, open the follow-up or receipt, review the alternatives, choose **Use this version** and save. Your edits remain available as another version. Only the current version triggers reminders or contributes to receipt totals. Switching versions leaves expired reminders off.

Automatic cleanup checks other labels for snoozed messages, pending reply reminders, follow-ups, receipts, linked events and attachments kept offline. Permanently deleting the message by hand or removing the account deletes its follow-ups and receipts. Settings backups exclude these local records, original mail and local calendars. Save records, messages, files and calendars separately before switching devices.

**When moving mail between accounts**, choose **Copy to…** to keep the original if any copy has local records, pins, tags or reminders. FluxMail keeps the original if you add records during transfer. Wait for the destination server to accept a copy before adding follow-ups, receipts or events to it.

**If you delete a whole local event by mistake**, choose **Undo** within eight seconds. The restored event keeps its original UID and reminder history. Importing the same file again skips that event. If a newer event with the same UID arrived in the meantime, Undo leaves it intact.

### Team workflows

| Task | Steps and checks |
| --- | --- |
| Review staff changes | In Contacts, choose **Import staff directory…**. Open a CSV or paste a table with headers. For existing addresses, review the old and new department, title and affected groups in **Job changes**. Missing staff stay in Contacts. Choose **Compare with a team…** to confirm changes to local groups. |
| Send statements individually | In **Mail merge…** map one column to **Individual attachment**. Enter exact filenames without paths. Select the files and check each recipient and attachment. The limits are 16 MiB per file and 64 MiB per batch. You can explicitly skip rows held for missing or ambiguous names. Template attachments go to everyone. A name or content match with a personal file stops the batch, even after you edit the table or switch to contacts. If a file cannot be read, reselect all files with that name together or use a template without attachments. Review again after changing the template or a source file on your computer. |
| Check a training notice | Open **Mail merge… → Batch history** to review queued messages. Sent means the sending service accepted the message. Bounces and receipts are matched to each original and recipient when reports reach this device. A receipt cannot prove someone read the notice. Record personal confirmations separately and draft individual follow-ups. Check Outbox before acting on an unknown result. |
| Share an inbox across shifts | FluxMail checks linked sent copies and queued replies. You’ll also see a count of replies queued or confirmed on this device through another account for that exact original. The other account’s subject and recipients stay private. If a reply appeared while you wrote, review the latest one, inspect queued replies or keep the draft. If older sent mail is still downloading or you lack read access, the check is incomplete. In that case, a quick reply from a notification opens the composer with your unsent text for review. |
| Search work accounts together | Enter filters in Advanced search and choose **Search a group of mailboxes…**. Select your work and project mailboxes and save a name. Each mailbox has its own device results, coverage, pages and retries. Approve each server separately. Only the name and mailbox selection are saved in the group. |
| Request approval or a review | In the composer, choose **Templates… → Office templates**. Pick an approval request, document review, acknowledgment request or meeting minutes. Preview before inserting. Replacing existing body text requires confirmation. Recipients, attachments and an existing subject stay in place. This prepares an editable email and does not start an approval process on a server. |
| Wait for specific replies | Open a sent message and choose **Review replies by person… → Wait for…**. Mark required To recipients. A response from someone in Cc leaves the reminder active. Automatic replies, other branches and incomplete headers still need checking. At the deadline, review who is still outstanding. A separate review checklist keeps manual control of completion. |
| Review a revised contract | In Attachment Center, select two plain text or fully readable DOCX files and choose **Compare document versions**. Check the source message times and swap versions if needed. The comparison covers up to 2,048 nonempty body paragraphs and 512 KiB of text per document. It excludes formatting, headers and footers. Scans, pending revisions and truncated text can prevent a complete comparison. Bidirectional control characters can change the order of digits. If FluxMail finds them, it stops the comparison so you can check the originals. On the sent review request choose **Versions…** to record each person's decision and link supporting mail. Confirm each new version separately. |
| Turn minutes or a handoff into actions | Select up to 500 messages in one account and choose **Create project follow-ups…**. On one follow-up, use **Manage action items… → Add list…**. Paste a list or read a CSV or TSV attached to the email. Choose **Match columns**, check action, owner and deadline and select new rows. Use `YYYY-MM-DD` or a timestamp with a time zone. Each of up to 50 actions can have its own deadline and reminder. Assigning an owner sends no notice. |
| Process repeated quotes | In an incoming message’s follow-up, open **Project templates**. Match the sender's full address, a subject phrase or a project number. When both conditions are set, both must match. Preview the actions, add them to the draft and save. Existing work is preserved. |
| Find one person’s unfinished work | In Follow-ups, choose **Open actions → Project, contact, action owner**. Choose an account and select or enter the complete owner label. Save it with a project, follow-up contact and search terms. For example, if Kim coordinates a purchase and Lee inspects the shipment, enter Kim as the contact and Lee as the action owner. Once Lee finishes, another person’s open actions won’t keep that item in the results. Use **Unassigned actions** for work without an owner. |
| Review or assign actions across meeting notes | In one message, use **Manage action items…** to find an action by title, owner or status. Hidden actions are preserved. For multiple messages, choose **Open actions** or **Unassigned actions**, select messages on the current page from one account and choose **Review actions…**. If two weekly meetings both have a budget review, try **budget purchasing** to narrow the results by project. Messages with the same subject show the sender and message time. Include a displayed date to narrow the results further. An action’s own deadline takes priority when set. Select all affects the current matches. Previous selections survive a new search. Choose **Review changes**, then assign an owner or mark just those actions done. The batch is saved together after all records are checked. Follow-up status and reminders stay unchanged. No notification is sent. Undo skips records edited since the change. |
| Share just one person’s checklist | Select messages in a specific owner or unassigned view and choose **Handoff**. In other views use **Handoff → Follow up by owner**. Identical labels are grouped, so check for namesakes. The filter ignores ASCII case. If two labels differ only in capitalization, choose one for the handoff. Only open actions in that group and their due dates appear by default. Source subjects and a CSV attachment are separate draft options that reset when you switch owners. Recipients stay blank. The regular CSV export in Follow-ups includes complete records with notes and other owners’ actions. |
| Hand off a project or prepare a weekly update | Save a project view in Follow-ups. Select items for a **Handoff** or open **Project week in review** for this week or last week. Review completions and reopenings during the local Monday–Sunday period, including work received earlier. Adding a project or owner alone creates no completion or reopening. Missing historical dates appear as unknown. Drafts leave recipients blank. Private notes and action details require separate choices. Shared actions include their deadlines and omit personal reminder times. |
| Find hours across time zones | Select **Show as free** for events such as birthdays. In **Offer times by email → Compare working hours**, enter each location’s time zone, weekdays and hours. Separate morning and afternoon shifts with a comma. The draft shows dates and times on both clocks, accounting for daylight saving. Only your visible calendars are checked. Ask guests to confirm availability. |
| Reserve candidate times | Select 2–5 options and optionally hold them on this device for 24 hours or 3 days. Discarding a draft leaves the holds in place. Return to **Offer times by email** to release them or choose one time. FluxMail rechecks conflicts and releases the other holds before opening an invitation draft. Your chosen time stays reserved through its post-meeting buffer or until the original hold expires, whichever comes first. |
| Schedule a recurring meeting | Select several weekdays or a monthly position such as the last Friday. Enter a count or an inclusive end date and preview the upcoming occurrences. Saved changes and exclusions still apply to matching dates. |
| Update a meeting you organized | Open a single meeting with a verified original invitation and choose **Update or cancel meeting**. Change the time or location or cancel, check the original guest list and send from the original mailbox. Updates reuse the meeting ID. Series, unverified organizers and uncertain deliveries are excluded. Guests can still use **Suggest another time** to draft a message and respond separately. |
| Reconcile a month of receipts | Record separate invoice numbers, amounts, states and supporting files for one message. Review each invoice with a matching number. Zero-value receipts stay on file and are excluded from new claims. Pick one mailbox and month, then **Review month** to check all pages by message date, excluding ignored items. Use smaller batches above 10,000 messages or 10,000 invoices. Review totals by currency, repeated numbers, missing amounts and reimbursed items. Select individual invoices and choose their supporting documents in the draft. FluxMail checks amounts and duplicate numbers again before drafting. Review the list again if anything changed. |
| Track supplements and partial payments | Choose **Save a local batch** when drafting a claim. In **Claim history**, review attached files and sending updates, mark returns, record installments per invoice or draft a supplement for returned items. If delivery is unconfirmed, check with finance before resending. Batch entries leave the source receipt status unchanged. |

**Before sending**, you can enable **External recipients** in account settings. It is off by default and applies to one mailbox at a time. List subdomains separately. FluxMail checks To, Cc and Bcc. After changing a shared mailbox, review the sender and existing attachments again. If a merge stops partway through, retry only rows known to have stayed out of the queue. For uncertain rows, check Outbox and Sent first.

Projects, actions and review records stay on this device. Check what you can share before copying, exporting or including details in email. Drafts may sync to the mail server according to account settings.

**For shared JMAP mailboxes**, check **Advanced → Mailbox to open** in account settings. **The server’s default** selects a mailbox on first connection. If an administrator changes the default later, FluxMail keeps sending and receiving through the original mailbox. If that mailbox becomes unavailable, select another one and review the switch before confirming.

Switching hides the previous mailbox’s saved views, project templates, claim history, invitation calendar and snoozed reminders until the original mailbox is identified again. Once the original mail syncs back, FluxMail reconnects each meeting to its verified invitation. A rescheduled occurrence can have a different source message from the series.

### Check a backup before switching devices

- To take over an archive, choose **Review archive** in data settings. Search local mbox and EML headers by sender, recipient, Cc or date. Check selected messages, target folder and upload behavior before importing. Cancelling the preview leaves the mailbox unchanged.
- Choose **Transfer saved views** to move task views and attachment filters for a mailbox. Transfer filters for all accounts separately. The new device matches the address and delegated target. Keep existing names by default or compare and replace individual views. Relative dates such as this week use the new device's calendar. Task searches allow up to 512 characters. Correct any invalid criteria before importing a file. In a comparison, [U+200B] marks a zero-width space that can change search results.
- If **Review earlier views…** appears after an upgrade, those views lack the ID of the default mailbox that was open. Verify the target and select only views that belong there. The others stay on this device for review after switching mailboxes. Incompatible filters are marked separately so you can recover the remaining views. Transfer any views you want to keep before removing the entire account.

1. Review the folders, message counts and missing originals before exporting. Use **Export local originals only** while offline and fill gaps once connected. If an mbox export misses messages or a settings backup misses local items, FluxMail saves a separate copy when the destination exists. Check the actual filename and omissions.
2. Retry failed files individually. If a Maildir subfolder name is ambiguous, correct the name or import the folder separately. A missing destination prevents restoration of the entire rule set for that account. An automatic reply also needs its specified sender and copy folder.
3. Open the mail and attachments on the new device before removing the old account. Pay particular attention to POP3 inboxes, local folders, unfinished sends, unsynced contacts and invitation calendars. Removing a local account does not cancel mail held for delivery on a server.

### Continue follow-ups and expenses on another device

1. On the original device, open **Settings → Data → Transfer local mail records** and choose an account. Use **Export account records…** on a computer or **Copy account records…** on a phone. A transfer covers up to 10,000 messages and 8 MiB in total. Only records linked to mail in the open mailbox are included. Switch to each delegated mailbox, sync the original messages and export it separately. Keep the unencrypted JSON private. It includes addresses, mailbox and message IDs, dates, folders, projects, actions, owners, notes and receipt details. CSV exports are for reference only.
2. On a phone, confirm before copying each part. Other apps may read your clipboard. Each part holds up to 240 KiB and keeps records for the same message together across folders. Paste and check it on a trusted device before choosing **Next part**. If a single group is too large, export a file from a computer.
3. Add the same account on the new device and sync original messages and replies. Choose **Import records…** or **Paste records…**. Review the account, additions and skipped items before confirming. FluxMail fills gaps in follow-ups, receipts, set-aside mail, snoozes and reply reminders while preserving existing records. Expired snoozes and reminders stay off. A reply reminder is skipped if its condition is met, the original is outside Sent or required recipients cannot be verified. Other matching records from the same email can still be imported.
4. Matching uses the account, Message-ID, sender and date. Multiple copies also need a matching folder. Drafts, Spam, Trash and ambiguous messages are skipped. If messages are missing, load older mail and import again. A single entry restored under All Mail stays there on repeat imports even if Inbox syncs later. Separate entries for different folders still match independently.

For JMAP and Microsoft shared mailboxes, verify the same target is open for export and import. Two devices using the server’s default can have different mailboxes open. Sync first and check the mailbox name. If an older file lacks the JMAP ID or Microsoft shared mailbox address, export again from the original mailbox on the source device. Switching away keeps its follow-ups, receipts and one-click request history on this device and pauses reminders. The export preview counts records for this account that still need their original mail, including records from other shared mailboxes. Both file and clipboard exports skip those records. Reopen each mailbox and let the original mail sync before exporting again. Removing the entire account also removes the saved records.

## Platforms

| Platform | Backend | Status |
|---|---|---|
| macOS | AppKit | ✓ |
| Windows | Win32 | ✓ |
| Linux | GTK 4 | ✓ |
| Android | Native Android UI | ✓ |
| iOS | UIKit | ✓ |
| Web | Remote engine over WebSocket | Planned |

## Quick start

**Requirements:** Rust (edition 2024), the `nsh` CLI at the same version as the `nsh-*` crates (0.11.0), and [`cargo-nextest`](https://nexte.st). On Linux, install the development libraries of GTK 4 and WebKitGTK 6.0 (`libgtk-4-dev` and `libwebkitgtk-6.0-dev` on Debian and Ubuntu); the app needs WebKitGTK 6.0 to run as well.

```sh
git clone https://github.com/zerx-lab/FluxMail.git
cd FluxMail

cargo run          # native desktop window, straight from the Rust root
nsh run            # same app through NSH; add --target ios | android | macos | linux | windows
```

Build an installer for the machine you are on, with [Task](https://taskfile.dev) and [Bun](https://bun.sh):

```sh
task package                  # the shipping build, fully optimized, written to .nsh/out
task package -- --fast        # without fat LTO: compiles much faster, for local tries
```

| System | Installer | Also needs |
|---|---|---|
| macOS | `.dmg` with the signed app | A signing identity (`FLUXMAIL_SIGN` picks one); without any, the app is signed ad hoc and opens on that Mac only |
| Windows | `FluxMail-setup.exe`, per user, no administrator rights | [Inno Setup 6](https://jrsoftware.org/isinfo.php): `winget install JRSoftware.InnoSetup` |
| Debian, Ubuntu / Fedora, openSUSE | `.deb` / `.rpm` | |
| Arch | `.pkg.tar.zst` | `base-devel` |

Without Task, run `bun scripts/package.ts`. Mobile apps are packaged with `nsh package --target ios` or `android`.

The app is Rust and native code from start to end: `cargo run`, `nsh run` and `nsh package` mount the root without a JavaScript VM.

## Architecture

The UI never talks to a mail server. It speaks a small, transport-neutral protocol, and the engine answers.

```mermaid
flowchart LR
    UI["UI pages<br/>src/pages"] --> Store["Store<br/>src/store"]
    Store -->|"Query / Command"| Backend{{"Backend"}}
    Backend -->|"Event stream"| Store
    Backend --> Local["LocalBackend<br/>in-process engine"]
    Backend -.-> Remote["Remote backend<br/>WebSocket (planned)"]
    Local --> Engine["fluxmail-engine"]
    Engine --> Storage[("SQLite")]
    Engine --> Keychain["System keychain"]
    Engine --> Drivers["IMAP · POP3 · JMAP<br/>Gmail · Graph · SMTP"]
```

- **`fluxmail-proto`** defines every `Query`, `Command` and `Event`. It compiles to `wasm32`, so a web or cloud host can reuse it unchanged.
- **`fluxmail-engine`** runs one worker per account, applies events in order and depends only on traits: storage, secrets, connectors and files.
- **Events are the only write path** into UI state. Commands never update lists optimistically.

<details>
<summary><b>Workspace crates</b></summary>
<br>

| Crate | Role |
|---|---|
| `fluxmail-proto` | IDs, values, queries, commands and events shared by every client and host |
| `fluxmail-engine` | Account workers, sync, outbox, MIME, rules, junk filter, contacts, export and backup |
| `fluxmail-store-sqlite` | Local database on SeaORM, with append-only migrations |
| `fluxmail-imap` · `fluxmail-pop3` | Hand-written IMAP and POP3 clients |
| `fluxmail-jmap` · `fluxmail-gmail` · `fluxmail-graph` | HTTPS mail APIs with native submission and contacts |
| `fluxmail-smtp` · `fluxmail-sieve` | SMTP submission and ManageSieve rules |
| `fluxmail-carddav` · `fluxmail-ldap` | CardDAV address books and LDAP directories |
| `fluxmail-oauth` | PKCE sign-in, loopback redirect, device code and token refresh |
| `fluxmail-crypto` | OpenPGP, S/MIME and Autocrypt |
| `fluxmail-mailauth` | DKIM, SPF, DMARC, ARC and BIMI |
| `fluxmail-autoconfig` | Provider presets, autoconfig, ISPDB, JMAP probing, DNS SRV/MX and Autodiscover |
| `fluxmail-net` | TCP and rustls transport with timeouts and cancellation |
| `fluxmail-translate` | Message translation providers |
| `fluxmail-host` | The engine with this machine's native services, shared by the app and the MCP server |
| `fluxmail-mcp` | The MCP server, a program of its own |

</details>

See [`AGENTS.md`](AGENTS.md) for the full architecture and [`DESIGN.md`](DESIGN.md) for the design system.

## Configuration

Password accounts need no setup. OAuth sign-in needs an application registration per provider, kept out of source control. Google and Microsoft need none where the FluxMail service is available, as described below.

```sh
export FLUXMAIL_OAUTH_CLIENTS='{
  "google":    { "client_id": "…", "client_secret": "…" },
  "microsoft": { "client_id": "…" },
  "yahoo":     { "client_id": "…", "client_secret": "…" }
}'
```

A missing entry only disables sign-in through that provider.

The FluxMail account, settings sync and anonymous statistics need the FluxMail service. Debug builds use `https://cloud.fluxmail.cn` and send no statistics to it; building with `FLUXMAIL_CLOUD_URL=http://127.0.0.1:8090` uses a service on this machine instead. Release builds have these features only when `FLUXMAIL_CLOUD_URL` is set while packaging, as in `FLUXMAIL_CLOUD_URL=https://… task package`. The release workflow takes it from the repository variable of that name. Google and Microsoft accounts sign in through that service, with or without a FluxMail account, using its own web registrations; the ones above serve the other providers, and Google and Microsoft when the service cannot be reached.

<details>
<summary><b>Where the registration comes from</b></summary>
<br>

The first source found wins; sources are never merged.

1. `FLUXMAIL_OAUTH_CLIENTS` at run time.
2. `FLUXMAIL_OAUTH_CLIENTS` at compile time, embedded into a release build.
3. `oauth.local.json` at the repository root (debug builds only, git-ignored).

Each entry needs `client_id`. Google and Yahoo also need `client_secret`; Microsoft accepts an optional `tenant`.

</details>

<details>
<summary><b>Redirects</b></summary>
<br>

Sign-in listens on a free loopback port by default. An entry may instead set **one** of:

- `loopback_port`: a fixed port, for providers that match the redirect address exactly.
- `redirect_uri`: a private-use scheme or `https` address the host app catches and passes to `CompleteAuthorization`.

</details>

<details>
<summary><b>Provider setup</b></summary>
<br>

- **Google**: in the OAuth client's Cloud project, enable the [Gmail API](https://console.cloud.google.com/apis/library/gmail.googleapis.com) and, for contacts, the [People API](https://console.cloud.google.com/apis/library/people.googleapis.com). Sign in with the mailbox's primary address. Without a registration, switch the Google form to an [app password](https://myaccount.google.com/apppasswords); mail then goes over IMAP and SMTP.
- **Microsoft**: grant the delegated `Contacts.ReadWrite` permission, plus `Contacts.ReadWrite.Shared` for shared mailboxes.
- Accounts signed in before contacts were requested keep their mail; sign in again to enable contacts.

</details>

## MCP server

`fluxmail-mcp` lets AI agents read, search and send mail over the [Model Context Protocol](https://modelcontextprotocol.io). It uses the same engine but is a separate program: it runs without the app and keeps its own accounts, database and keychain entries.

```sh
cargo build --release -p fluxmail-mcp
```

Register the server with your MCP client:

```json
{
  "mcpServers": {
    "fluxmail": {
      "command": "/path/to/fluxmail-mcp",
      "args": ["serve", "--files-dir", "/path/to/shared/files"]
    }
  }
}
```

Then ask the agent to set up your mailbox, for example "add my mailbox you@example.com". The servers are looked up, and a page opens in your browser to sign in on. The password goes from that page to your mail provider and the system keychain; the agent never sees it.

| Mailbox | What the page asks for |
|---|---|
| QQ, 163, 126, iCloud | An authorization code or app password; the page says where to get one |
| Gmail, Outlook, Yahoo | The provider's own sign-in, which needs an [OAuth registration](#configuration) |
| Gmail without a registration | An app password: tell the agent to use one |
| Any other | The password; if the servers are not found, tell the agent the IMAP or POP3 and SMTP servers |

The same works in a terminal with `fluxmail-mcp account add`; see `fluxmail-mcp account --help`.

| Tools | |
|---|---|
| Accounts | `add_account` `sign_in_account` `remove_account` |
| Read | `list_accounts` `list_mailboxes` `list_messages` `search_messages` `read_message` `read_thread` `get_attachment` `sync_mail` `list_outbox` |
| Send | `send_message` `cancel_outgoing` |

- `--read-only` leaves out the send tools and `remove_account`.
- `--files-dir` is the only directory attachments are sent from and saved to. Without it, no local file is touched.
- All sessions share one background process that holds the engine. It stops ten minutes after the last request, once no mail is waiting to leave.

> [!WARNING]
> Mail is written by strangers and may try to instruct the agent. Keep your client's confirmation on for `send_message`, or use `--read-only`.

## Extending the UI

The Rust root ships without a JS VM. A dynamic edition, `App.tsx`, mounts the same native modules from TSX and adds hot-swappable extensions on top of the same engine.

```tsx
import { mount, Text } from "nsh";
import { App, ExtensionSlot, WorkspacePlace } from "fluxmail/native";

mount(() => (
  <App>
    <ExtensionSlot slot="titlebarEnd" id="acme.status" render={() => <Text>Synced</Text>} />
    <WorkspacePlace id="acme.automations" label="Automations" render={() => <Text>Rules</Text>} />
  </App>
));
```

- **Modules**: compose the app from parts such as `MailListModule`, `MailReaderModule` or `ComposeModule`.
- **Slots and surfaces**: inject into named slots with `ExtensionSlot`, replace whole surfaces with `SurfaceOverride`.
- **Isolation**: each contribution catches its own errors and cleans up on unmount or hot reload.

Run `nsh dev App.tsx` for ~120 ms hot reload. `nsh check` regenerates the typings in `.nsh/types/fluxmail/native.d.ts`.

<details>
<summary><b>Shipping signed UI updates</b></summary>
<br>

Updates are off by default. Before packaging `App.tsx`, set `updater.url`, `updater.publicKey` and `updater.packages.roots` in `nsh.json`, and certify the release key for the app's `id` with `nsh certify`. Keep root secrets offline.

```sh
# The build number must exceed the installed app and every earlier package.
nsh publish App.tsx --build 2 --key release.secret --cert release.cert -o ui-2.nshpkg
nsh verify ui-2.nshpkg --root root.pub
nsh update-manifest --entry App.tsx --package ui-2.nshpkg --key manifest.secret
```

Publish the package, manifest and signature together. The app stages a verified bundle for the next launch and falls back to the last healthy UI if it fails. New native APIs still need a new binary.

> [!WARNING]
> Packages can use the native mail bridge. Ship only first-party releases: module boundaries are not a sandbox.

</details>

## Development

```sh
cargo lint      # clippy on every crate and target, warnings are errors
cargo nt        # every test through cargo-nextest
nsh check       # cargo check, then type-check the TSX
nsh test        # cargo test, then the headless *.test.tsx suites
cargo fmt
```

> [!TIP]
> Build with [huacnlee/cargo](https://github.com/huacnlee/cargo), the Cargo fork NSH is developed with. It builds each dependency once across projects and worktrees and keeps its cache within a size limit.
>
> ```sh
> curl -fsSL https://huacnlee.github.io/cargo/install.sh | sh
> ```

Contributors: read [`AGENTS.md`](AGENTS.md) for conventions, lints and test layout before opening a change.

## License

FluxMail is licensed under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`). If you distribute a modified version, or let others use one over a network, you must offer them its source code under the same license.
