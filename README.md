# FluxMail

A cross-platform mail client on NSH, written in Rust. The UI (`src/`) speaks a transport-neutral protocol
(`crates/fluxmail-proto`) to a mail engine (`crates/fluxmail-engine`); native builds run the engine in-process over a
SQLite database (`crates/fluxmail-store-sqlite`). The web build needs a remote engine and is not available yet.
See `AGENTS.md` for the architecture and `DESIGN.md` for the design system.

```sh
cargo lint                   # clippy on every crate and target, warnings are errors
cargo nt                     # all tests through cargo-nextest
nsh run                      # this machine's backend; --target ios, android, macos, linux or windows
nsh check                    # cargo check of the crate, then type checks App.test.tsx
nsh test                     # cargo test, then App.test.tsx: the root tested from TypeScript, headless; --target to run it on a platform
nsh test nsh.json --trace    # headless: what the root mounts, and the time of each commit
nsh package --target android # or ios, macos, linux, windows
```

`nsh run` and `nsh package` mount the root without QuickJS: the app is Rust and native code from start to end. Rust
edits rebuild and restart the app.

```sh
cargo run
```

This starts the root directly on the machine's native desktop backend: GTK 4 on Linux, AppKit on macOS, Win32 on
Windows. Install the backend's development libraries before building.

The `nsh` commands build the app's runners from the NSH crates `Cargo.toml` depends on: crates.io's at the version of
the `nsh` you run (keep the `nsh-*` dependencies at that version when you upgrade `nsh`), or an NSH checkout's by path.

## Formal verification

Install Task, Bun, Rust with rustup and Lean with elan. Run `task formal:setup` once to prepare cargo-hax
and the shared Lake packages. Run `task formal` to check the memory index, policy models, extracted Rust
contracts, proof dependencies and mutation counterexamples. Regular app builds need none of the proof tools.

`hax.toml` lists the functions covered. `task formal:rust -- engine` checks outbox recovery and release,
IMAP epoch and cursor decisions, contact recency, OAuth identity and CardDAV origin checks, unsubscribe
and remote image policy, and backup version, identity and key ownership decisions. A missing account
cannot turn an account-bound private key into a global key during restore. The restore skips that key
and reports a warning. `task formal:rust -- storage` checks SQLite migration decisions and mailbox
ownership gates. `task formal:rust -- protocol` checks attachment restrictions, their merge
against the policy model, and both transfer restrictions after a blocked finding. The model proves
that an arbitrary sequence of merges preserves existing restrictions.
`task formal:memory` reads `.omp/memory/` directly in Lean. It checks metadata and anchor paths and proves
that IDs, kinds and summaries match the index one-to-one. Review factual claims against their sources.
There are no session hooks or Git-based expiry prompts.
The same task checks policy models over classified inputs. The engine proofs relate those models to
the extracted decisions. Parsing, DNS, transport, durable writes and the callers that act on each
decision remain runtime boundaries. Lean also checks the SMTP final reply and retry decision,
IMAP snapshot consistency, OAuth claim selection, CSS resource sequences and the reader's image
sources. The cancellation proof covers requests during a pending poll. The migration proof covers
failures before commit and either atomic outcome at interrupted commit. Key replacement compensates
for a failed metadata write when the secret service accepts the recovery operation.

A missing or malformed final SMTP reply leaves acceptance uncertain. Automatic retries stop because
the same observation can mean either delivery or loss. Explicitly unverified or malformed identity
verification claims prevent OAuth sign-in from falling back to a different identity source.

Each scenario keeps independent propositions in `Spec/` and their proofs in `Verification/`.
Every registered contract and extracted function needs a mutation with a Lean counterexample.
The external audit checks empty templates and a single `MailboxId` wrapper over `i64` carried by
outbox copies. Never edit generated files.
Register new `Query`, `Command` and `Event` variants in `scripts/formal/features.ts` with their
contracts or an external assumption and a regression test. `task formal` and `task formal:coverage`
run the registered Rust tests by exact name and reject ignored or missing tests.
The registry covers individual decisions. Existing operations without entries remain outside that guarantee.

`task formal:dev` lists Rust and target changes since the fork from `origin/main` (or `HEAD`
without that remote) and exits nonzero on differences. `task formal:coverage BASE=HEAD` re-extracts
and checks changes in app and crate sources and build scripts. `task formal:guard -- BASE HEAD`
compares protected files and project decisions. Both commands exit nonzero locally when review is needed.
Pull requests require independent approval of the current revision for changes outside extraction
or to protected baselines. Rerun both checks after approval. Push jobs report coverage gaps when a
previous revision exists. Require `Lean memory and hax proofs` and `Protected specifications`
in branch protection and restrict direct pushes. Approval cannot waive a missing contract or failed proof.

## Mail protocols and sign-in

The native engine provides IMAP, POP3, JMAP, Gmail REST and Microsoft Graph through `fluxmail-proto`.
IMAP and POP3 accounts send through SMTP. JMAP, Gmail and Graph use their own submission APIs.
The engine also exposes server filters through ManageSieve and supports OpenPGP and S/MIME.
Filter rules and the automatic reply go through the same protocol on every account whose server runs them:
a Sieve script that FluxMail writes (and never overwrites if somebody else wrote the active one), or the
server's own rules API.
Open a message to see its conversation or respond to a meeting invitation. For mailing lists,
choose **More reading options → Unsubscribe** to review and confirm the request.
The reader keeps the sender's HTML layout and typography without applying the
app theme to the message. Wide messages scale down to fit the pane. For very wide tables, scroll
sideways or use the left and right buttons above the message.
Scripts and tracking pixels stay blocked. Remote images require permission.
Plain text is used when HTML is unavailable. Switching back to a
recent folder can show cached rows while the list refreshes. Use the selection controls to act on
multiple messages, and the account menu to manage folders.

Manage sender identities and signatures in Accounts. Use the rules settings for server filters and
automatic replies on supported accounts. The composer offers templates, signing, encryption and
scheduled sending. Keep FluxMail running for sends held on this device. Check the outbox for
cancellation availability.

OAuth uses an application registration for each provider. Set `FLUXMAIL_OAUTH_CLIENTS` to a JSON
object containing the registrations available to your installation. A release build can carry the
registration itself: set `FLUXMAIL_OAUTH_CLIENTS` when you compile it and the value is embedded in
the binary. Debug builds also support an ignored `oauth.local.json` at the repository root. The
environment variable at run time takes precedence over the embedded registration, which takes
precedence over `oauth.local.json`; the sources are not merged.
Provider keys are `google`, `microsoft` and `yahoo`. Each entry has a `client_id`. Google and Yahoo
also require `client_secret`, and Microsoft accepts an optional `tenant`. A missing registration
affects only sign-in through that provider. Keep the configuration outside source control.

By default sign-in listens on the loopback interface (`127.0.0.1`, or `[::1]` when the machine has no
IPv4 loopback) on a free port. An entry can instead declare how the provider redirects the browser:
`loopback_port` fixes the listener's port, for a provider that matches the registered redirect
address exactly, and `redirect_uri` names a private-use scheme or an `https` address the host app
catches itself. The sign-in then starts no listener, and the caught address goes to
`CompleteAuthorization`. An entry cannot declare both. Microsoft accounts can also sign in with a
device code (`AuthorizeWithDeviceCode`): the engine answers with `DeviceCodeIssued`, and the person
enters the code at the address it carries on any device. Google offers no device code sign-in for
Gmail scopes, so other providers answer with an unsupported failure.

For Gmail REST, enable the [Gmail API](https://console.cloud.google.com/apis/library/gmail.googleapis.com)
in the Google Cloud project that owns the OAuth client. Sign in with the mailbox's primary Google
address. The client requests the [full mail scope](https://developers.google.com/workspace/gmail/api/auth/scopes)
for permanent deletion. Gmail synchronizes with the mailbox history during the account's sync rounds.
The first page requests message headers. Open a message to fetch its contents, or use
**Download older messages** to extend the local history. Gmail charges each request inside
a batch separately. A per-user quota error applies to this account in the OAuth client's
Cloud project. Check the project's effective limits in the
[Gmail API quota console](https://console.cloud.google.com/apis/api/gmail.googleapis.com/quotas).

For Gmail REST accounts, open **Archive** beside **All Mail**, or expand **Categories**
for Important, Starred, Primary, Social, Promotions, Updates and Forums. These views use
synced messages and do not create labels. Archive excludes messages found in the same
account's Inbox, Sent, Drafts, Spam or Trash. Results can change while folders sync.
To include older mail, open **All Mail** and choose **Download older messages**.

Contacts sync with the account's own server when it keeps them and no CardDAV server is configured:
JMAP Contacts (RFC 9610), Google People for Gmail, and Outlook contacts for Microsoft Graph. Gmail
needs the [People API](https://console.cloud.google.com/apis/library/people.googleapis.com) enabled
in the same Google Cloud project, and the sign-in requests the contacts scope; a Microsoft
registration needs the delegated `Contacts.ReadWrite` permission (and `Contacts.ReadWrite.Shared`
for shared mailboxes). An account signed in before FluxMail asked for contacts keeps its mail
working; only its contacts fail until the person signs in again. Graph has no contact groups.

Discovery can send a domain to a DNS-over-HTTPS resolver and the full email address to Microsoft
Autodiscover. Microsoft discovery runs after the domain-based lookups.
Sync saves only a hint about the advertised unsubscribe method in the message summary, not the
recipient's link. The reader checks the original message's DKIM signature over both unsubscribe
headers only when you request one-click unsubscribe. A failed request never sends mail or opens a
page automatically. Review and confirm each alternative separately, including all copied recipients.
FluxMail blocks local destinations and does not offer a blocked link as a browser fallback.

On direct connections, if DNS returns proxy-style addresses in `198.18.0.0/15`, FluxMail asks
the same DNS-over-HTTPS service used for DKIM for the destination hostname, not the link or token.
It connects only to checked public addresses and still verifies TLS for the original host.
With an explicit proxy, the proxy resolves hostnames instead.

If submission loses its connection before the server's answer reaches the client, the outbox keeps
the message for manual review. Retrying it can deliver another copy. After SMTP confirms acceptance,
recovery resumes filing the sent copy.

Native engine clients can request an undo window of 1 to 86400 seconds with `SendWithUndo`.
When the JMAP account supports the requested delay, its server holds the submission. Other accounts
hold it in the local outbox and need FluxMail running to release it. The outbox keeps the deadline
across restarts. For a server-held message, `CancelOutgoing` queues a request. Wait for
`OutgoingCanceled` before reporting success. `MessageSent` means the submission became final.

`SendLater` holds a send until a Unix time `at`, in the outbox, and `CancelOutgoing` takes it back
before then, also after a restart. A JMAP server that allows a delay that long holds it, as for an
undo window. With `server_hold`, an SMTP server that offers `FUTURERELEASE` (RFC 4865) within its
advertised interval and latest date, or a Microsoft Graph account (deferred send time), holds it
instead, so the mail leaves with FluxMail closed. Neither can give the message back: the outbox
item's `scheduled.cancelable` is `false` once the server has it. Gmail, and any time past or beyond
a server's limit, is held on this device.

`MarkMailboxRead` marks a whole folder read at once and tells the server as one queued operation,
so it also covers mail never downloaded here and works offline. Mail that reached the server
afterwards stays unread.

`MoveMessages` and `CopyMessages` also take a folder of another account. The copy is stored in
the target account with its flags, and a move deletes the original only after the target's server
holds the copy, so a refused upload leaves the original where it was. Messages whose body was
never downloaded are fetched first.

`FetchThread` completes a conversation with the members the server holds that this device has not
synced: Gmail, JMAP and Graph list a conversation themselves, IMAP searches every stored folder for
the conversation's `Message-ID`, `References` and `In-Reply-To`.

Each account has a local junk filter, off until `SetJunkFilter` switches it on. `MarkJunk` always
teaches it, so it is useful at once. Once it has learned at least 20 messages of each kind, new
unread inbox mail it scores as junk goes to the junk folder the way `MarkJunk` moves it. Mail the
server already marked `$Junk` or `$NotJunk` is left alone.

A folder or a whole account exports to mbox or Maildir, written in chunks, so a large mailbox does
not have to fit in memory; Maildir folders and trees import back with their flags. `ExportBackup`
writes the settings, rules, local contacts, saved searches and public keys as one file, without
passwords or tokens (private keys only when a passphrase protects them). `RestoreBackup` only adds:
an account already here keeps its server settings and credentials, and a restored account asks for
its credentials again.
Saved searches for a specific account or mailbox use its address and folder path during restore.
If an older backup only has device-local IDs, or a folder has not synced yet, restore skips that
search and includes a warning. Global and role-based searches remain portable.

## Title bar, theme, languages and window glass

On the desktops the window hides the system's title bar and the app draws its own: each column of the mail window
carries its title in it (`src/ui/pane.rs`), and the welcome draws one across (`src/ui/titlebar.rs`), both on
`nsh_base`'s `title_bar()`. The system keeps drawing its window buttons over it (macOS's traffic lights, Windows 11's
caption buttons, GTK's window controls), and the bar keeps its content clear of them and drags the window.

- **Theme**: `theme.json` (shadcn `cssVars`, named by `nsh.json` `"theme"`) is the base; each file in `themes/`
  overrides a few tokens of it (an accent palette). The settings' appearance tab picks light / dark / system and the
  palette.
- **Languages**: every user-facing string is a key in `locales/en.json` and `locales/zh.json` (Simplified Chinese,
  the fallback of every `zh-*` system language); both files hold the same keys. A new language is a new file there and
  an entry in `LOCALES` in `src/i18n.rs` (`cargo run` and the Rust tests load translations from it; `nsh run` reads
  `locales/` itself).
- **Window glass** (macOS, Windows 11): in Appearance, adjust background opacity separately from blur.
  Choose Custom to blend 0–100% of the native blur into the backdrop. macOS defaults to System and respects
  Reduce Transparency. Windows also offers None, Soft (Mica) and Strong (Acrylic). The reader stays solid,
  as do windows on Linux, mobile and the web.

The person's choices are saved on the device in NSH storage (`fluxmail.preferences`), not in the mail engine.

## Modular UI, dynamic extensions and `.nshpkg` hot updates

`cargo run`, `nsh run` and `nsh package` use the Rust root without a JS VM. For the dynamic edition use
`nsh run App.tsx` or `nsh package App.tsx --target macos` (or another native target). Both use the same Rust mail
engine. The dynamic edition adds a command to hide/show quick reply without discarding the current draft.

`App.tsx` mounts trusted modules inside the native shell. Each has an id, version, minimum host API, component
and optional reactive enablement and minimum dependency versions. Changing version remounts that module;
disabling it removes its registrations and dependent modules. Use unique ids for contributions across the bundle.
Only named surfaces can be replaced directly. See `.nsh/types/fluxmail/native.d.ts` after `nsh check` for all keys.

- **Standalone composable modules**: `AppProvider`, `WorkbenchModule`, `MailModule`, `MailSidebarModule`,
  `MailListModule`, `MailReaderModule`, `ContactsModule`, `SettingsModule`, `AccountsSettingsModule`,
  `AppearanceSettingsModule`, `WelcomeModule`, `ComposeModule`, `TaskBellModule`, `AddAccountDialogModule`.
- **Declarative hot-swap & slot injection**: `ExtensionSlot` (`titlebarStart`, `titlebarEnd`, `activityRailTools`,
  `sidebarTop`, `sidebarBottom`, `mailboxBanner`, `mailboxActions`, `readerHeader`, `readerActions`, `composeToolbar`,
  `composeFooter`, `contactsHeader`, `settingsAccountsAfter`, `settingsAppearanceAfter`, `welcomeActions`,
  `workbenchOverlay`), `SurfaceOverride` (including `workbench`, `mail`, `mailSidebar`, `mailList`, `mailReader`,
  `readerEnvelope`, `readerQuickReply`, `contacts`, `compose`, `settings`, `settingsAccounts`, `welcome`),
  `WorkspacePlace`, `SettingsSectionExt`, and `CommandExt`. Each contribution isolates panics/exceptions via
  `catch_error` and cleans up automatically on unmount or HMR.
- **Protocol host modules**: `FluxMailStore` (`query`, `command`, `accounts`, `mailboxes`, `syncStates`, `outbox`,
  `onEvent`), `FluxMailNav`, `FluxMailPrefs`, and `ExtensionHost` (`apiVersion` = `2`).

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

### Shipping signed UI updates

Updates are off by default. Before packaging **App.tsx**, set `updater.url` in `nsh.json` to your HTTPS
`latest.json`, `updater.publicKey` to the base64 manifest public key, and `updater.packages.roots` to an array
of trusted base64 root public keys. Keep root secrets offline. Certify the release key for this application's
exact `id` using `nsh certify`. Only trust first-party releases: the package can use the native mail bridge;
module boundaries do not sandbox untrusted code.

```sh
# Use a build higher than the installed app and all earlier packages.
nsh publish App.tsx --build 2 --key release.secret --cert release.cert -o ui-2.nshpkg
nsh verify ui-2.nshpkg --root root.pub
nsh update-manifest --entry App.tsx --package ui-2.nshpkg --key manifest.secret
```

Publish the package, manifest and signature together. The installed dynamic edition checks in the background
and stages a verified bundle for the next launch. NSH falls back to the previous healthy or bundled UI if the trial
fails. One package replaces the TSX bundle, not individual installed plugins. New native APIs require a new binary.

Run a TSX entry with `nsh dev App.tsx` (~120 ms TSX hot reload) or `nsh run App.tsx`; `nsh check` regenerates
`.nsh/types/fluxmail/native.d.ts` and type-checks all TSX against the Rust signatures.
NSH-generated files stay in `.nsh/`: runner sources in `.nsh/rust/` and default packages in `.nsh/out/`.
Cargo keeps its normal `target/` directory and respects your existing `CARGO_TARGET_DIR`.

We recommend building with [huacnlee/cargo](https://github.com/huacnlee/cargo), the Cargo NSH is developed with: a
drop-in fork that builds each dependency once for all your projects and Git worktrees and keeps its build directory
under a size limit on its own, with nothing to configure. It builds under `~/.cargo/targets/` and still puts the
binaries in `target/`; it replaces `~/.cargo/bin/cargo`, and its README says how to put rustup's back.

```sh
curl -fsSL https://huacnlee.github.io/cargo/install.sh | sh     # Windows: irm https://huacnlee.github.io/cargo/install.ps1 | iex
```
