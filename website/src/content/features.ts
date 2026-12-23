export interface FeatureGroup {
  id: string;
  title: string;
  lead: string;
  items: readonly { title: string; text: string }[];
}

export const featureGroups: readonly FeatureGroup[] = [
  {
    id: "receive",
    title: "收信",
    lead: "不用挨个登录网页邮箱，也不用记服务器地址。",
    items: [
      {
        title: "全部邮箱一起看",
        text: "所有账户的新邮件排在同一个列表里，也可以随时只看其中一个。",
      },
      { title: "自动找到服务器", text: "输入邮箱地址，常见邮箱和企业邮箱的收发设置会自动填好。" },
      {
        title: "验证码直接复制",
        text: "收到登录验证码时，FluxMail 会把它识别出来，点一下就能复制。",
      },
      { title: "外文邮件可以翻译", text: "在阅读窗口里翻译邮件，原文随时可以切换回来。" },
    ],
  },
  {
    id: "organize",
    title: "整理",
    lead: "先处理要紧的，其余的让它晚点再来。",
    items: [
      {
        title: "稍后处理",
        text: "选今天晚些时候、明天上午或下周，邮件会先离开收件箱，到时间再回来。",
      },
      {
        title: "没回复就提醒你",
        text: "发出重要邮件后，如果对方一直没有回复，FluxMail 会提醒你跟进。",
      },
      {
        title: "按内容搜索",
        text: "搜主题、发件人、收件人和正文。常用的搜索可以保存下来，有附件的邮件能单独列出。",
      },
      {
        title: "一键退订",
        text: "对支持的邮件列表直接发送退订请求。只有验证过发件人签名的邮件才会提供一键退订。",
      },
      {
        title: "学得会的垃圾邮件过滤",
        text: "你标记过什么是垃圾邮件，FluxMail 就在本机学习，不上传内容。",
      },
    ],
  },
  {
    id: "send",
    title: "发信",
    lead: "重复的内容写一次，发送的时间自己定。",
    items: [
      { title: "定时发送", text: "晚上写好，第二天早上再发。发送之前可以随时取消。" },
      { title: "邮件模板", text: "把常写的通知存成模板，下次直接套用。" },
      {
        title: "邮件合并",
        text: "准备一份收件人表格，每个人都会收到一封写着自己名字的单独邮件。",
      },
      {
        title: "多个身份和签名",
        text: "用不同的名字、地址和签名发信，工作和私人邮件不会混在一起。",
      },
    ],
  },
  {
    id: "keep",
    title: "保存",
    lead: "邮件是你的，换软件也带得走。",
    items: [
      { title: "导出和导入", text: "支持 mbox、eml 和 Maildir 这些通用格式。" },
      {
        title: "备份设置",
        text: "设置、规则和联系人可以一起备份。私钥只在你选择时加入，并用口令保护。",
      },
      { title: "同步通讯录", text: "联系人与 Google、Outlook 和支持 CardDAV 的服务双向同步。" },
    ],
  },
];

export const securityPoints = [
  {
    shape: "lock",
    title: "密码只进系统钥匙串",
    text: "授权码和登录凭据由 macOS、Windows 或手机系统自带的钥匙串保管。FluxMail 直接连接你的邮箱服务商，收发全程使用加密连接。",
  },
  {
    shape: "shield",
    title: "打开邮件，不等于暴露自己",
    text: "邮件里的脚本和跟踪像素默认被拦下，远程图片在你需要时才加载。发件人不会因为你点开邮件，就知道你什么时候看过。",
  },
  {
    shape: "envelope",
    title: "重要的信，只有对方能打开",
    text: "支持 OpenPGP 和 S/MIME 端到端加密与签名。加密以后，邮箱服务商也读不到正文。",
  },
] as const;

export type Shape = (typeof securityPoints)[number]["shape"];
