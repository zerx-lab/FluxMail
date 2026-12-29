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
