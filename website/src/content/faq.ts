export interface Question {
  question: string;
  answer: string;
}

export const faq: readonly Question[] = [
  {
    question: "FluxMail 是什么？",
    answer:
      "FluxMail 是一款邮箱客户端，把多个邮箱放在一个窗口里收发。它有 macOS、Windows、Linux、Android 和 iOS 版本，界面支持简体中文和英文。",
  },
  {
    question: "现在可以下载吗？",
    answer: "FluxMail 还在开发中，安装包会在下载页发布。下载页会显示每个系统的最新状态。",
  },
  {
    question: "支持哪些邮箱？",
    answer:
      "支持 QQ、163、126、新浪、阿里邮箱、Outlook、Gmail、iCloud、Yahoo 和 Fastmail，也支持腾讯、阿里、网易的企业邮箱。其他邮箱只要提供 IMAP、POP3 或 JMAP 服务，也可以添加。",
  },
  {
    question: "授权码是什么？为什么不能用邮箱密码？",
    answer:
      "授权码是邮箱服务商给客户端单独发的密码。QQ、163 等邮箱规定客户端必须用授权码登录。这样即使授权码泄露，也可以单独停用，不影响你的邮箱密码。",
  },
  {
    question: "我的密码和邮件存在哪里？",
    answer:
      "密码、授权码和登录凭据存在系统钥匙串里，邮件副本存在你自己的设备上。FluxMail 直接连接你的邮箱服务商收发邮件。",
  },
  {
    question: "没有网络时能看邮件吗？",
    answer: "可以查看和搜索已经下载到本机的邮件。恢复网络后，FluxMail 会继续同步。",
  },
  {
    question: "可以把邮件导出来备份吗？",
    answer:
      "可以。文件夹或整个账户都能导出为通用的 mbox 或 Maildir 格式，其他邮件软件也能打开。另外还能备份设置、规则和联系人，备份里不会包含密码。",
  },
];
