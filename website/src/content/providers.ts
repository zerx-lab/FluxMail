export interface Provider {
  slug: string;
  name: string;
  icon: string;
  /** Address endings, or who the guide is for when the domain is the company's own. */
  covers: string;
  title: string;
  /** The question's answer in one paragraph, quotable on its own. */
  answer: string;
  /** What goes in the password box, absent when the sign-in happens in the browser. */
  credential?: string;
  steps: readonly { title: string; text: string }[];
  servers?: { imap: string; smtp: string };
  notes: readonly string[];
  source: { label: string; url: string };
}

/** Day the steps were last compared with the providers' own help pages. */
export const checkedOn = "2026-12-23";

const finish = (credential: string) => ({
  title: "回到 FluxMail 完成添加",
  text: `选择“添加账户”里的“其他邮箱”，输入完整邮箱地址。FluxMail 会自动找到服务器，把${credential}粘贴到密码框即可。`,
});

const browser = (name: string) => [
  {
    title: "在 FluxMail 里输入邮箱地址",
    text: `打开“添加账户”，输入你的 ${name} 地址，然后选择继续。`,
  },
  {
    title: "在浏览器里登录",
    text: `FluxMail 会打开 ${name} 的官方登录页。密码和两步验证都在那个页面里完成，FluxMail 看不到你的密码。`,
  },
  {
    title: "同意授权，回到 FluxMail",
    text: "确认授权后，登录凭据会存进系统钥匙串，邮件开始同步。",
  },
];

export const providers: readonly Provider[] = [
  {
    slug: "qq",
    name: "QQ 邮箱",
    icon: "qq",
    covers: "@qq.com、@foxmail.com",
    title: "QQ 邮箱怎么添加到 FluxMail",
    answer:
      "QQ 邮箱要用 16 位授权码登录，不能用 QQ 密码。在电脑浏览器登录 QQ 邮箱，进入“设置 → 账号与安全 → 安全设置”，开启 POP3/IMAP/SMTP 服务并生成授权码，再把它填进 FluxMail。",
    credential: "授权码",
    steps: [
      {
        title: "打开 QQ 邮箱的安全设置",
        text: "在电脑浏览器登录 QQ 邮箱，点右上角头像，进入“设置 → 账号与安全 → 安全设置”。",
      },
      {
        title: "开启服务，生成授权码",
        text: "点“开启服务”开通 POP3/IMAP/SMTP，再点“生成授权码”。按提示用 QQ 密码或手机 QQ 扫码验证身份，就会得到 16 位授权码。",
      },
      finish("授权码"),
    ],
    servers: { imap: "imap.qq.com:993（SSL/TLS）", smtp: "smtp.qq.com:465（SSL/TLS）" },
    notes: [
      "修改 QQ 密码后，旧授权码会失效，需要重新生成。",
      "不再使用某台设备时，可以在“设备管理 → 授权码管理”里停用对应的授权码。",
    ],
    source: { label: "QQ 邮箱帮助中心", url: "https://help.mail.qq.com/detail/106/985" },
  },
  {
    slug: "163",
    name: "网易 163 / 126 邮箱",
    icon: "netease",
    covers: "@163.com、@126.com、@yeah.net",
    title: "163 邮箱怎么添加到 FluxMail",
    answer:
      "163、126 和 yeah.net 邮箱要用客户端授权码登录，不能用邮箱密码。登录网页版邮箱，在“设置 → POP3/SMTP/IMAP”里点“新增授权密码”，再把得到的授权码填进 FluxMail。",
    credential: "授权码",
    steps: [
      {
        title: "打开网页版邮箱的设置",
        text: "登录网页版邮箱，点页面上方的“设置”，选择“POP3/SMTP/IMAP”。",
      },
      {
        title: "新增授权密码",
        text: "确认 IMAP/SMTP 服务已经开启，点“新增授权密码”，按页面提示完成验证。授权码只显示一次，先复制下来。",
      },
      finish("授权码"),
    ],
    servers: { imap: "imap.163.com:993（SSL/TLS）", smtp: "smtp.163.com:465（SSL/TLS）" },
    notes: [
      "126 邮箱的服务器是 imap.126.com 和 smtp.126.com，yeah.net 同理。FluxMail 会自动填好。",
      "授权码找不回来。忘了就在同一个页面再新增一个。",
    ],
    source: {
      label: "网易邮箱帮助中心",
      url: "https://help.mail.163.com/faqDetail.do?code=d7a5dc8471cd0c0e8b4b8f4f8e49998b374173cfe9171305fa1ce630d7f67ac286624f309a1a7089",
    },
  },
  {
    slug: "exmail",
    name: "腾讯企业邮箱",
    icon: "qq",
    covers: "使用企业微信邮箱的公司域名",
    title: "腾讯企业邮箱怎么添加到 FluxMail",
    answer:
      "腾讯企业邮箱（企业微信邮箱）开启安全登录后，要用客户端专用密码登录。在网页版的“设置 → 邮箱绑定”里生成新密码，再填进 FluxMail。如果看不到入口，请联系公司的邮箱管理员。",
    credential: "客户端专用密码",
    steps: [
      {
        title: "确认允许使用客户端",
        text: "企业邮箱的 IMAP/SMTP 由公司控制。管理员可以在企业微信管理端的“协作 → 邮件 → 安全管理 → 客户端访问权限”里开启。",
      },
      {
        title: "生成客户端专用密码",
        text: "登录网页版企业邮箱，进入“设置 → 邮箱绑定”，在客户端专用密码一项点“生成新密码”。",
      },
      finish("客户端专用密码"),
    ],
    servers: {
      imap: "imap.exmail.qq.com:993（SSL/TLS）",
      smtp: "smtp.exmail.qq.com:465（SSL/TLS）",
    },
    notes: ["关闭邮箱的安全登录后，已生成的客户端专用密码会全部失效。"],
    source: { label: "企业微信帮助中心", url: "https://open.work.weixin.qq.com/help2/pc/19902" },
  },
  {
    slug: "aliyun",
    name: "阿里企业邮箱",
    icon: "aliyun",
    covers: "使用阿里邮箱的公司域名",
    title: "阿里企业邮箱怎么添加到 FluxMail",
    answer:
      "阿里企业邮箱建议用三方客户端安全密码登录。在网页版的“账户与安全 → 账户安全”里开启它并生成 16 位密码，再填进 FluxMail。新购的企业邮箱默认禁止三方客户端，需要管理员先放行。",
    credential: "三方客户端安全密码",
    steps: [
      {
        title: "确认允许使用三方客户端",
        text: "新购的阿里企业邮箱默认禁止三方客户端。如果登录一直失败，请管理员先在后台允许。",
      },
      {
        title: "开启并生成安全密码",
        text: "登录网页版邮箱设置，进入“账户与安全 → 账户安全”，打开“三方客户端安全密码”，点“生成新密码”并完成手机验证。密码只显示一次，先复制下来。",
      },
      finish("安全密码"),
    ],
    servers: {
      imap: "imap.qiye.aliyun.com:993（SSL/TLS）",
      smtp: "smtp.qiye.aliyun.com:465（SSL/TLS）",
    },
    notes: ["开启安全密码后，原来的邮箱密码不能再用于客户端登录。"],
    source: {
      label: "阿里云帮助中心",
      url: "https://help.aliyun.com/zh/document_detail/444269.html",
    },
  },
  {
    slug: "netease-qiye",
    name: "网易企业邮箱",
    icon: "netease",
    covers: "使用网易企业邮箱的公司域名",
    title: "网易企业邮箱怎么添加到 FluxMail",
    answer:
      "网易企业邮箱可以用客户端授权码登录。在网页版的“设置 → 客户端授权码”里开启并生成授权密码，再填进 FluxMail。如果没有这个入口，请联系公司的邮箱管理员。",
    credential: "授权密码",
    steps: [
      {
        title: "打开客户端授权码",
        text: "登录网页版企业邮箱，进入“设置 → 客户端授权码”并开启。也可以请管理员在管理后台的“账号管理”里开启。",
      },
      { title: "生成授权密码", text: "按页面提示生成授权密码，然后复制下来。" },
      finish("授权密码"),
    ],
    servers: {
      imap: "imaphz.qiye.163.com:993（SSL/TLS）",
      smtp: "smtphz.qiye.163.com:465（SSL/TLS）",
    },
    notes: ["上面是杭州机房的服务器。FluxMail 会按公司域名自动查找，一般不需要手动填写。"],
    source: {
      label: "网易企业邮箱知识广场",
      url: "https://office.163.com/helpCenter/mail/d/1967865131602903042.html",
    },
  },
  {
    slug: "outlook",
    name: "Outlook",
    icon: "outlook",
    covers: "@outlook.com、@hotmail.com、@live.com",
    title: "Outlook 邮箱怎么添加到 FluxMail",
    answer:
      "Outlook 和 Hotmail 邮箱不需要授权码。在 FluxMail 里输入邮箱地址，浏览器会打开微软官方登录页，登录并同意授权后就能使用。",
    steps: browser("Outlook"),
    notes: ["公司或学校的 Microsoft 365 账户可能需要管理员同意授权。"],
    source: {
      label: "Microsoft 支持",
      url: "https://support.microsoft.com/zh-cn/outlook",
    },
  },
  {
    slug: "gmail",
    name: "Gmail",
    icon: "gmail",
    covers: "@gmail.com",
    title: "Gmail 怎么添加到 FluxMail",
    answer:
      "Gmail 不需要填写密码。在 FluxMail 里输入 Google 邮箱地址，浏览器会打开 Google 官方登录页，登录并同意授权后就能使用。",
    steps: browser("Google"),
    notes: ["使用 Gmail 时，你的网络需要能够访问 Google 服务。"],
    source: { label: "Gmail 帮助中心", url: "https://support.google.com/mail" },
  },
  {
    slug: "icloud",
    name: "iCloud 邮件",
    icon: "icloud",
    covers: "@icloud.com、@me.com、@mac.com",
    title: "iCloud 邮件怎么添加到 FluxMail",
    answer:
      "iCloud 邮件要用 App 专用密码登录，不能用 Apple 账户密码。在 account.apple.com 的“登录和安全”里生成 App 专用密码，再填进 FluxMail。Apple 账户需要先开启双重认证。",
    credential: "App 专用密码",
    steps: [
      { title: "登录 Apple 账户", text: "在浏览器打开 account.apple.com 并登录。" },
      {
        title: "生成 App 专用密码",
        text: "在“登录和安全”里选择“App 专用密码”，点“生成 App 专用密码”，按屏幕提示操作。",
      },
      finish("App 专用密码"),
    ],
    servers: {
      imap: "imap.mail.me.com:993（SSL/TLS）",
      smtp: "smtp.mail.me.com:587（STARTTLS）",
    },
    notes: ["更改 Apple 账户密码后，所有 App 专用密码都会自动撤销，需要重新生成。"],
    source: { label: "Apple 支持", url: "https://support.apple.com/zh-cn/102654" },
  },
];

export const findProvider = (slug: string) => providers.find((item) => item.slug === slug);
