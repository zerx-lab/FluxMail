import type { Copy } from "./copy";

const finish = (credential: string) => ({
  title: "Add it in FluxMail",
  text: `Open “Add account”, choose “Other email”, then enter your full address and the ${credential}.`,
});

/** `address` and `signIn` name the app's choices and buttons as `locales/en.json` does. */
const browserSteps = (address: string, signIn: string, company: string) => [
  { title: "Enter your address", text: `Open “Add account” in FluxMail, ${address}.` },
  {
    title: "Sign in with your browser",
    text: `Press “${signIn}”, then sign in on ${company}’s own page, including two-step verification.`,
  },
  { title: "Allow access", text: "Return to FluxMail. Your mail starts syncing." },
];

export const en: Copy = {
  slogan: "All your mail in one place",
  nav: {
    home: "Home",
    features: "Features",
    security: "Privacy & security",
    help: "Help",
    download: "Download",
    main: "Main",
    menu: "Menu",
    openMenu: "Open menu",
    skip: "Skip to content",
    product: "Product",
    addMailbox: "Add a mailbox",
    policy: "Privacy policy",
    trademarks: "Mail service names and logos belong to their owners.",
  },
  motion: { pause: "Pause motion", play: "Play motion" },
  theme: { toLight: "Switch to light appearance", toDark: "Switch to dark appearance" },
  home: {
    meta: {
      title: "FluxMail: a desktop mail app for every account",
      description:
        "Gmail, Outlook, iCloud, QQ Mail and work accounts in one app for macOS, Windows and Linux. Unified inbox, snooze, scheduled send and end-to-end encryption.",
    },
    badge: "Open source · AGPL-3.0",
    eyebrow: "Local-first desktop mail",
    headline: ["All your mail,", "in one place."],
    facts: {
      desktop: "Desktop",
      mobile: "Mobile",
      mobileValue: "In development",
    },
    chapters: "Page sections",
    lead: "FluxMail is a desktop mail app that brings Gmail, Outlook, iCloud, QQ Mail and work accounts into a single inbox.",
    get: "Get FluxMail",
    explore: "See features",
    mailboxes: "Supported mailboxes",
    sources: {
      qq: "QQ Mail",
      netease: "NetEase Mail",
      aliyun: "Alibaba Mail",
      outlook: "Outlook",
      gmail: "Gmail",
      icloud: "iCloud Mail",
    },
    demoNote: "Interactive demo with sample messages.",
    providers: {
      title: "Works with your mailbox",
      text: "Choose a mailbox for setup steps. Other mailboxes with IMAP, POP3 or JMAP work too.",
    },
    moreHelp: "More help",
    closing: {
      title: "Download for desktop",
      text: "Available for macOS, Windows and Linux.",
    },
  },
  day: {
    title: "A day of mail, handled",
    merged: {
      title: "Unified inbox",
      text: "New mail from every account in one view, or one account at a time.",
      rows: [
        {
          icon: "outlook",
          from: "Dana Whitfield",
          subject: "December expenses due Friday",
          time: "9:42 AM",
        },
        {
          icon: "gmail",
          from: "Owen Hart",
          subject: "Re: Venue contract signed",
          time: "9:31 AM",
        },
        {
          icon: "icloud",
          from: "Northbridge",
          subject: "Your sign-in code",
          time: "8:58 AM",
        },
      ],
    },
    later: {
      title: "Snooze",
      text: "Choose a time. The message returns to your inbox then.",
      subject: "December expenses due Friday",
      from: "Dana Whitfield",
      choices: ["Later today", "Tomorrow morning", "Next week"],
    },
    letters: {
      title: "Mail merge",
      text: "One template and a recipient list, personalized for each person.",
      names: ["Ms. Reyes", "Mr. Cole", "Hannah"],
      greeting: ["Hi ", ","],
      body: "Our year-end reception is on the 30th at 2 PM in the main hall. We hope to see you there.",
    },
    scheduled: {
      title: "Scheduled send",
      text: "Write it now, send it at eight tomorrow. Cancel anytime before then.",
      subject: "Weekly report: week 52",
      to: "To: Martin Shaw",
      day: "Tomorrow",
      time: "8:00 AM",
      button: "Schedule",
    },
  },
  features: {
    meta: {
      title: "Features | FluxMail",
      description:
        "Unified inbox, verification codes, translation, snooze, full-text search, one-click unsubscribe, scheduled send, mail merge, calendar invitations and contact sync.",
    },
    title: "Features",
    lead: "Read, organize, send and back up.",
    groups: [
      {
        id: "receive",
        title: "Read",
        lead: "Every account, one inbox.",
        items: [
          {
            title: "Unified inbox",
            text: "See new mail from all accounts together, or one account at a time.",
          },
          {
            title: "Automatic setup",
            text: "Enter your address and server settings are filled in automatically.",
          },
          {
            title: "Verification codes",
            text: "Codes are detected in messages and ready to copy.",
          },
          {
            title: "Translation",
            text: "Translate a message in place and switch back to the original anytime.",
          },
          {
            title: "Calendar invitations",
            text: "Check the time and accept or decline inside the message.",
          },
        ],
      },
      {
        id: "organize",
        title: "Organize",
        lead: "Important mail first.",
        items: [
          {
            title: "Snooze",
            text: "Move a message out of the inbox and bring it back when due.",
          },
          { title: "Reply reminders", text: "Get a reminder to follow up when no one answers." },
          {
            title: "Full-text search",
            text: "Search subjects, people and message text. Save the searches you repeat.",
          },
          {
            title: "Attachment Center",
            text: "Find files by name, contact or subject, and preview them.",
          },
          {
            title: "One-click unsubscribe",
            text: "Leave a mailing list without opening a web page.",
          },
          { title: "Spam filter", text: "Learns from your marks, entirely on your device." },
        ],
      },
      {
        id: "send",
        title: "Send",
        lead: "Write once. Reach everyone on time.",
        items: [
          {
            title: "Scheduled send",
            text: "Choose when a message goes out. Cancel before it does.",
          },
          { title: "Undo send", text: "Take a message back within a few seconds." },
          { title: "Templates", text: "Save common text as templates and reuse it anytime." },
          {
            title: "Mail merge",
            text: "Import a recipient list and send each person their own message.",
          },
          {
            title: "Identities and signatures",
            text: "Separate names, addresses and signatures for work and home.",
          },
        ],
      },
      {
        id: "keep",
        title: "Back up",
        lead: "Export, backup and sync.",
        items: [
          { title: "Export and import", text: "Export to mbox or Maildir, and import eml files." },
          { title: "Backup and restore", text: "Back up settings, rules and contacts together." },
          { title: "Contact sync", text: "Two-way sync with Google, Outlook and CardDAV." },
        ],
      },
    ],
  },
  security: {
    meta: {
      title: "Privacy & security | FluxMail",
      description:
        "Passwords in the system keychain, mail on your device. FluxMail connects directly to your mail service, blocks scripts and tracking pixels, and supports OpenPGP and S/MIME.",
    },
    title: "Privacy & security",
    lead: "Your mail stays on your device. FluxMail connects directly to your mail service.",
    more: "Learn more",
    google:
      "When you sign in with Google, FluxMail accesses your Gmail messages, mailbox settings and contacts only so that you can read, send and organize mail and manage contacts in the app.",
    points: [
      {
        title: "Passwords in the system keychain",
        text: "Your operating system keeps your credentials. Connections go straight to your mail service, always encrypted.",
      },
      {
        title: "No tracking",
        text: "Scripts and tracking pixels are blocked, remote images load on request, and senders can’t tell when you read a message.",
      },
      {
        title: "End-to-end encryption",
        text: "OpenPGP and S/MIME. Only the recipient can read an encrypted message.",
      },
    ],
    details: [
      {
        title: "Spot impersonation",
        text: "DKIM, SPF and DMARC checks confirm that a message comes from the domain it claims.",
      },
      {
        title: "Backups without passwords",
        text: "Backups hold settings, rules and contacts. Private keys are optional and protected by a passphrase.",
      },
    ],
    detailsLabel: "Protection",
    data: {
      title: "Where your data lives",
      columns: ["Data", "Stored in", "Leaves your device"],
      rows: [
        {
          what: "Passwords and app passwords",
          where: "System keychain",
          leaves: "When signing in to your mail service",
        },
        {
          what: "Mail and attachments",
          where: "Your device and your mail service",
          leaves: "When syncing and sending",
        },
        { what: "Spam filter training", where: "Your device", leaves: "Never" },
        {
          what: "Text you translate",
          where: "Not stored",
          leaves: "Sent to Google Translate only when translating",
        },
      ],
    },
  },
  policy: {
    meta: {
      title: "Privacy policy | FluxMail",
      description:
        "How FluxMail accesses, uses, stores and shares your data, including Gmail and Google Contacts data, and how to delete it.",
    },
    title: "Privacy policy",
    lead: "FluxMail is a mail app made by zerx-lab. This policy explains how the FluxMail app and the FluxMail account service handle your data.",
    updated: "Last updated: December 29, 2026",
    sections: [
      {
        id: "access",
        title: "Google data we access",
        items: [
          "FluxMail accesses your Google data only after you sign in with Google and give consent.",
          "Gmail messages: read, search, compose, send, organize and permanently delete mail, to provide the features of a mail app.",
          "Gmail settings: read and change mailbox settings such as filters, so that you can manage them in the app.",
          "Google Contacts: read and change contacts, to show, edit and sync your address book.",
          "Email address: to confirm which account you signed in to.",
        ],
      },
      {
        id: "device",
        title: "Stored on your device",
        items: [
          "Mail, attachments and contacts synced from Google are stored on your device. The app talks to Google directly, not through FluxMail’s servers.",
          "Mailbox passwords and sign-in credentials are kept in your operating system’s keychain.",
        ],
      },
      {
        id: "account",
        title: "Handled by or stored on FluxMail’s servers",
        items: [
          "A FluxMail account is optional. If you create one, we store your email address, a hash of your password, the platform and app version of your signed-in devices, when you last used it, and a record of account activity.",
          "When you create an account or change its email address or password, we send a verification code or a notice to your email address. Alibaba Cloud Direct Mail delivers them.",
          "When you sign in with Google or Microsoft, our server completes the authorization and later token renewals for the app. A mailbox you do not sync needs no FluxMail account: its refresh token is stored only on your device, and is neither stored nor logged when it passes through our server.",
          "When you are signed in to a FluxMail account and sync a Gmail or Outlook mailbox, its authorization (a refresh token) is stored encrypted on our server, so that your other devices need no new sign-in. The app only receives short-lived access tokens. The server does not use this authorization to read your mail or contacts.",
          "Settings you choose to sync are stored encrypted. They include mailbox addresses, server settings, signatures, tags and contacts you created in FluxMail. They do not include mail, passwords, private keys or contacts synced from Google.",
          "Administrators view synced settings only to handle support or security issues, and every view is recorded. The admin console does not show them your authorizations.",
          "Server request logs contain IP address, time and request path. We use them to fix faults and prevent abuse.",
        ],
      },
      {
        id: "usage",
        title: "Anonymous usage statistics",
        items: [
          "Once a day the app reports a random install number, the operating system platform, the processor architecture and the app version. The statistics are not linked to an account and contain no email address or mail content.",
          "You can turn them off under Settings, About.",
        ],
      },
      {
        id: "protection",
        title: "How we protect data",
        items: [
          "Connections between the app and Google, and between the app and FluxMail’s servers, are encrypted with TLS.",
          "Authorizations and synced settings on our server are encrypted with AES-256-GCM. The keys are not stored in the database.",
          "For FluxMail account passwords we store only an Argon2 hash, so we cannot know the original password.",
        ],
      },
      {
        id: "sharing",
        title: "Sharing with third parties",
        items: [
          "We do not sell your data, use it for advertising, or use it to train general-purpose AI models.",
          "When you use translation, the text to translate is sent to Google Translate.",
          "The app connects directly to your mail service. To show sender logos, verify where mail comes from and check for updates, it also contacts the websites of sender domains, DNS services and the update download server.",
          "Otherwise we disclose data held on our servers only when the law requires it.",
        ],
      },
      {
        id: "delete",
        title: "Retention and deletion",
        items: [
          "Removing a mailbox in the app deletes its data from that device. It does not delete the synced copy on our server.",
          "Turning off sync for a mailbox, or deleting the cloud settings, under FluxMail account in Settings deletes the matching settings and authorizations from our server and asks Google to revoke the authorization. If another FluxMail account still uses the same mailbox, the authorization is deleted but not revoked.",
          "To delete your whole FluxMail account, email us from the address you registered with. The account, synced settings, authorizations and activity record are deleted together.",
          "You can also revoke FluxMail’s access at any time in your Google Account, under third-party apps and services.",
        ],
      },
    ],
    google: {
      title: "Limited Use of Google data",
      text: "FluxMail’s use and transfer to any other app of information received from Google APIs will adhere to the Google API Services User Data Policy, including the Limited Use requirements.",
      link: "Read the Google API Services User Data Policy",
    },
    contact: {
      title: "Contact",
      text: "For privacy questions, or to access or delete your data, email",
    },
  },
  download: {
    meta: {
      title: "Download FluxMail",
      description: "Download FluxMail for desktop on macOS, Windows and Linux.",
    },
    mobile: "Android and iOS apps are in development.",
    mobileTitle: "Mobile",
    inDevelopment: "In development",
    versionLabel: "Latest version",
    soon: "Coming soon",
    soonLead: "The desktop release is coming soon for macOS, Windows and Linux.",
    title: "Download FluxMail",
    ready: "Choose your system to download.",
    unavailable: "Couldn’t load release information. Try again later.",
    platforms: "Versions by system",
    current: "This device",
    missing: "Not available yet",
    files: {
      "macos-arm64": "Apple silicon · DMG",
      "macos-x86_64": "Intel · DMG",
      "windows-x64": "64-bit installer · EXE",
      "windows-arm64": "ARM64 installer · EXE",
      "linux-deb-x64": "DEB package · x64",
      "linux-deb-arm64": "DEB package · arm64",
      "linux-rpm-x64": "RPM package · x64",
      "linux-rpm-arm64": "RPM package · arm64",
      "linux-tar-x64": "Archive · x64",
      "linux-tar-arm64": "Archive · arm64",
    },
    button: (platform) => `Download for ${platform}`,
    version: (version) => `Version ${version}`,
  },
  help: {
    meta: {
      title: "Help: mailbox setup and app passwords | FluxMail",
      description:
        "Setup steps, app passwords and server settings for Gmail, Outlook, iCloud, QQ Mail, NetEase, Tencent Exmail and Alibaba Mail.",
    },
    title: "Help",
    lead: "Pick your mailbox for setup steps.",
    providers: "Setup steps by mailbox",
    faqTitle: "Questions",
    faq: [
      {
        question: "Which mailboxes work?",
        answer:
          "Gmail, Outlook, iCloud, Yahoo, Fastmail, QQ Mail, 163, 126, Sina and Alibaba Mail, plus business mail from Tencent, Alibaba and NetEase. Any other mailbox with IMAP, POP3 or JMAP works too.",
      },
      {
        question: "Which systems are supported?",
        answer: "Desktop builds support macOS, Windows and Linux. Android and iOS are in development.",
      },
      {
        question: "What is an app password?",
        answer:
          "A separate password your mail service issues for app access, revocable on its own. iCloud, QQ Mail and 163 use it instead of your main password.",
      },
      {
        question: "Where are my passwords and mail stored?",
        answer: "Passwords are in the system keychain. Mail is on your device.",
      },
      {
        question: "Does it work offline?",
        answer: "Downloaded mail can be read and searched offline, then syncs when you reconnect.",
      },
      {
        question: "Can I export my mail?",
        answer:
          "Export a folder or account to mbox or Maildir, which other mail clients can open.",
      },
    ],
  },
  guide: {
    breadcrumb: "Breadcrumb",
    covers: (covers) => `For ${covers}`,
    steps: "Steps",
    servers: "Server settings",
    serversLead: "FluxMail fills these in for you.",
    imap: "Incoming (IMAP)",
    smtp: "Outgoing (SMTP)",
    notes: "Good to know",
    checked: "Last checked",
    source: "Source",
  },
  guides: [
    {
      slug: "gmail",
      name: "Gmail",
      covers: "@gmail.com",
      title: "Add Gmail",
      metaTitle: "Add Gmail | FluxMail",
      answer: "Enter your Gmail address, sign in on Google’s page and allow access.",
      steps: browserSteps(
        "choose “Google”, then enter your Gmail address",
        "Sign in with Google",
        "Google",
      ),
      notes: [
        "Your network must be able to reach Google.",
        "You can also press “Use an app password instead”. Turn on 2-Step Verification, then create one at myaccount.google.com/apppasswords.",
      ],
      source: "Gmail Help",
    },
    {
      slug: "outlook",
      name: "Outlook",
      covers: "@outlook.com, @hotmail.com, @live.com",
      title: "Add Outlook",
      metaTitle: "Add Outlook | FluxMail",
      answer:
        "Enter your Outlook or Hotmail address, sign in on Microsoft’s page and allow access.",
      steps: browserSteps(
        "choose “Other email”, enter your Outlook address, then press “Continue”",
        "Sign in with browser",
        "Microsoft",
      ),
      notes: ["Work and school Microsoft 365 accounts may need approval from an administrator."],
      source: "Microsoft Support",
    },
    {
      slug: "icloud",
      name: "iCloud Mail",
      covers: "@icloud.com, @me.com, @mac.com",
      title: "Add iCloud Mail",
      metaTitle: "iCloud Mail app-specific password and setup | FluxMail",
      answer:
        "iCloud Mail uses an app-specific password. Create one under “Sign-In and Security” at account.apple.com, then enter it in FluxMail. Your Apple Account needs two-factor authentication.",
      steps: [
        {
          title: "Sign in to your Apple Account",
          text: "Open account.apple.com in a browser and sign in.",
        },
        {
          title: "Generate an app-specific password",
          text: "Under “Sign-In and Security”, choose “App-Specific Passwords” and generate one.",
        },
        finish("app-specific password"),
      ],
      notes: ["Changing your Apple Account password revokes every app-specific password."],
      source: "Apple Support",
    },
    {
      slug: "qq",
      name: "QQ Mail",
      covers: "@qq.com, @foxmail.com",
      title: "Add QQ Mail",
      metaTitle: "QQ Mail authorization code and setup | FluxMail",
      answer:
        "QQ Mail uses a 16-character authorization code. Turn on POP3/IMAP/SMTP under 设置 → 账号与安全 → 安全设置 (Settings → Account & security → Security) on the web, generate the code, then enter it in FluxMail.",
      steps: [
        {
          title: "Open the security settings",
          text: "Sign in to QQ Mail on a computer, click your avatar, then go to 设置 → 账号与安全 → 安全设置 (Settings → Account & security → Security).",
        },
        {
          title: "Generate the code",
          text: "Click 开启服务 (Enable service), then 生成授权码 (Generate code), and verify your identity.",
        },
        finish("authorization code"),
      ],
      notes: [
        "Changing your QQ password revokes the code.",
        "Revoke codes under 设备管理 → 授权码管理 (Devices → Authorization codes).",
      ],
      source: "QQ Mail Help Center (Chinese)",
    },
    {
      slug: "163",
      name: "NetEase 163 / 126",
      covers: "@163.com, @126.com, @yeah.net",
      title: "Add NetEase 163 / 126",
      metaTitle: "163 / 126 Mail authorization code and setup | FluxMail",
      answer:
        "163, 126 and yeah.net use an authorization code. Create one under 设置 → POP3/SMTP/IMAP (Settings) on the web, then enter it in FluxMail.",
      steps: [
        {
          title: "Open the mail settings",
          text: "Sign in on the web, click 设置 (Settings) at the top and choose POP3/SMTP/IMAP.",
        },
        {
          title: "Create the code",
          text: "Make sure IMAP/SMTP is on, click 新增授权密码 (Add authorization code) and verify your identity. The code is shown once, so copy it.",
        },
        finish("authorization code"),
      ],
      notes: [
        "126 uses imap.126.com and smtp.126.com. yeah.net follows the same pattern.",
        "Lost the code? Create another on the same page.",
      ],
      source: "NetEase Mail Help Center (Chinese)",
    },
    {
      slug: "exmail",
      name: "Tencent Exmail",
      covers: "company domains on WeCom mail",
      title: "Add Tencent Exmail",
      metaTitle: "Tencent Exmail client password and setup | FluxMail",
      answer:
        "With secure sign-in on, Tencent Exmail uses a client password. Generate one under 设置 → 邮箱绑定 (Settings → Mailbox binding) on the web, then enter it in FluxMail.",
      steps: [
        {
          title: "Check client access",
          text: "An administrator turns it on in the WeCom console under 协作 → 邮件 → 安全管理 → 客户端访问权限 (Collaboration → Mail → Security → Client access).",
        },
        {
          title: "Generate a client password",
          text: "Sign in on the web, go to 设置 → 邮箱绑定 (Settings → Mailbox binding) and click 生成新密码 (Generate new password).",
        },
        finish("client password"),
      ],
      notes: ["Turning secure sign-in off revokes every client password."],
      source: "WeCom Help Center (Chinese)",
    },
    {
      slug: "aliyun",
      name: "Alibaba Mail",
      covers: "company domains on Alibaba Mail",
      title: "Add Alibaba Mail",
      metaTitle: "Alibaba Mail client password and setup | FluxMail",
      answer:
        "Alibaba Mail uses a security password for third-party clients. Turn it on under 账户与安全 → 账户安全 (Account & security → Account security) on the web, generate the 16-character password, then enter it in FluxMail.",
      steps: [
        {
          title: "Check client access",
          text: "New Alibaba Mail plans block third-party clients until an administrator allows them.",
        },
        {
          title: "Generate a security password",
          text: "In the web settings, go to 账户与安全 → 账户安全 (Account & security → Account security), turn on 三方客户端安全密码 (Third-party client password), click 生成新密码 (Generate new password) and verify by phone. It is shown once, so copy it.",
        },
        finish("security password"),
      ],
      notes: ["Once it is on, your mailbox password no longer works in mail apps."],
      source: "Alibaba Cloud Help Center (Chinese)",
    },
    {
      slug: "netease-qiye",
      name: "NetEase Business Mail",
      covers: "company domains on NetEase Business Mail",
      title: "Add NetEase Business Mail",
      metaTitle: "NetEase Business Mail authorization code and setup | FluxMail",
      answer:
        "NetEase Business Mail uses a client authorization code. Turn it on under 设置 → 客户端授权码 (Settings → Client authorization code) on the web, generate the code, then enter it in FluxMail.",
      steps: [
        {
          title: "Turn on client codes",
          text: "Sign in on the web and go to 设置 → 客户端授权码 (Settings → Client authorization code). If it is missing, an administrator can enable it under 账号管理 (Accounts).",
        },
        { title: "Generate the code", text: "Follow the prompts, then copy the code." },
        finish("authorization code"),
      ],
      notes: [
        "These servers are for the East China (Hangzhou) region. North China accounts use imap.qiye.163.com:993 and smtp.qiye.163.com:465, both with SSL/TLS.",
        "FluxMail recognizes the region from your domain’s MX records.",
      ],
      source: "NetEase Business Mail Help (Chinese)",
    },
  ],
  notFound: {
    title: "Page not found",
    text: "This page doesn’t exist or has moved.",
    home: "Go to home page",
  },
  llms: {
    facts: [
      "Type: mail client",
      "Systems: macOS, Windows, Linux (Android and iOS in development)",
      "Interface languages: English, Simplified Chinese",
      "Status: desktop release available",
    ],
    pages: "Pages",
    full: "The full text of these pages",
  },
  demo: {
    label: "FluxMail interface demo",
    accounts: [
      { id: "work", name: "Work", icon: "outlook" },
      { id: "gmail", name: "Gmail", icon: "gmail" },
      { id: "icloud", name: "iCloud", icon: "icloud" },
    ],
    mails: [
      {
        id: "expense",
        account: "work",
        category: "primary",
        from: "Dana Whitfield",
        address: "dana@example.com",
        time: "9:42 AM",
        date: "Dec 23, 2026, 9:42 AM",
        subject: "December expenses due Friday",
        body: [
          "Hi all,",
          "Please send your December expense reports to Finance by the end of Friday. Sort receipts by date, and attach the approval for anything over $200.",
          "The form is attached. It is new this year, so please don’t reuse the old one.",
        ],
        attachment: { name: "Expense report 2026.xlsx", size: "48 KB", icon: "table" },
      },
      {
        id: "meeting",
        account: "work",
        category: "primary",
        from: "Priya Nair",
        address: "priya@example.com",
        time: "9:15 AM",
        date: "Dec 23, 2026, 9:15 AM",
        subject: "Thursday meeting moved to 3 PM",
        body: [
          "Hi everyone,",
          "Thursday’s team meeting moves to 3 PM, same room on the third floor.",
          "If you need the projector, please come ten minutes early.",
        ],
        unread: true,
      },
      {
        id: "code",
        account: "gmail",
        category: "updates",
        from: "Northbridge",
        address: "no-reply@example.com",
        time: "8:58 AM",
        date: "Dec 23, 2026, 8:58 AM",
        subject: "Your sign-in code",
        body: [
          "You are signing in to Northbridge. The code is valid for 10 minutes. Don’t share it.",
        ],
        code: "482916",
        unread: true,
      },
      {
        id: "contract",
        account: "icloud",
        category: "primary",
        from: "Owen Hart",
        address: "owen@example.com",
        time: "Yesterday",
        date: "Dec 22, 2026, 4:20 PM",
        subject: "Re: Venue contract signed",
        body: [
          "The contract is signed. A scan is attached.",
          "I’ll post the original tomorrow. Is your front desk the right address? A phone number for the courier would help.",
        ],
        attachment: { name: "Venue contract, signed.pdf", size: "2.1 MB", icon: "fileText" },
        starred: true,
      },
      {
        id: "birthday",
        account: "gmail",
        category: "primary",
        from: "Mom",
        address: "mom@example.com",
        time: "Yesterday",
        date: "Dec 22, 2026, 12:05 PM",
        subject: "Lunch this weekend?",
        body: [
          "Dad bought a big fish and is cooking it on Saturday.",
          "No need to bring anything. Just come early.",
        ],
      },
    ],
    recipient: "Alex Morgan",
    groups: { split: "Split inbox", mailboxes: "Mailboxes" },
    places: {
      inbox: "Inbox",
      primary: "Primary",
      updates: "Updates",
      promotions: "Promotions",
      social: "Social",
      forums: "Forums",
      pinned: "Pinned",
      aside: "Set aside",
      starred: "Starred",
      important: "Important",
      snoozed: "Snoozed",
      reminders: "Reminders",
      drafts: "Drafts",
      sent: "Sent",
      archive: "Done",
      all: "All Mail",
      junk: "Spam",
      trash: "Trash",
    },
    archive: "Archive",
    moved: {
      inbox: "Moved to “Inbox”",
      archive: "Message archived",
      junk: "Moved to Spam",
      trash: "Moved to Trash",
    },
    filters: { all: "All", unread: "Unread", starred: "Starred" },
    mail: "Mail",
    commands: "Search commands",
    sidebar: "Mailbox sidebar",
    showSidebar: "Show mailbox sidebar",
    hideSidebar: "Hide mailbox sidebar",
    switchAccount: "Switch account",
    allAccounts: "All accounts",
    accountUnread: (account, count) => `${account}, ${count} unread`,
    unreadSuffix: "unread",
    appearance: "Demo appearance",
    light: "Switch to light mode",
    dark: "Switch to dark mode",
    folders: "Folders",
    updated: "Just updated",
    markAllRead: "Mark all as read",
    search: "Search mail",
    filter: "Filter messages",
    thisWeek: "This week",
    noMatch: "No matching messages",
    empty: "No messages",
    restart: "Start over",
    back: "Back",
    delete: "Delete",
    markRead: "Mark as read",
    markUnread: "Mark as unread",
    star: "Star",
    unstar: "Unstar",
    markJunk: "Mark as spam",
    quickReply: "Quick reply…",
    noSelection: "No message selected",
    noSelectionHint: "Choose a message to read it here.",
    undo: "Undo",
    dismiss: "Dismiss",
    to: "To",
    attachment: (size) => `1 attachment · ${size}`,
    code: "Verification code",
    copyCode: "Copy verification code",
    copied: "Copied",
  },
};
