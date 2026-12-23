/** Sample mail for the interactive window on the home page. Every person and company is made up. */
export const demoAccounts = [
  { id: "work", name: "公司邮箱", icon: "aliyun" },
  { id: "qq", name: "QQ 邮箱", icon: "qq" },
  { id: "163", name: "163 邮箱", icon: "netease" },
] as const;

export type AccountId = (typeof demoAccounts)[number]["id"];

export interface DemoMail {
  id: string;
  account: AccountId;
  from: string;
  /** Background of the initial, one of the app's avatar colors. */
  tint: string;
  time: string;
  subject: string;
  body: readonly string[];
  attachment?: { name: string; size: string };
  code?: string;
  unread?: boolean;
}

export const demoMails: readonly DemoMail[] = [
  {
    id: "expense",
    account: "work",
    from: "财务部 林珊",
    tint: "#ADC9FF",
    time: "09:42",
    subject: "十二月报销，周五前交",
    body: [
      "各位同事：",
      "十二月的报销单请在本周五下班前交到财务部。发票请按日期排好，超过 1000 元的附上审批单。",
      "表格在附件里，今年换了新版，旧表不能用了。",
    ],
    attachment: { name: "报销单（新版）.xlsx", size: "48 KB" },
    unread: true,
  },
  {
    id: "meeting",
    account: "work",
    from: "行政部 陈默",
    tint: "#A6E2D2",
    time: "09:15",
    subject: "周四例会改到下午三点",
    body: [
      "大家好：",
      "周四的部门例会改到下午三点，地点还是三楼小会议室。",
      "需要投影的同事请提前十分钟到。",
    ],
    unread: true,
  },
  {
    id: "code",
    account: "qq",
    from: "云桥办公",
    tint: "#CEBBFF",
    time: "08:58",
    subject: "你的登录验证码",
    body: ["你正在登录云桥办公。验证码 10 分钟内有效，请不要告诉任何人。"],
    code: "482 916",
  },
  {
    id: "contract",
    account: "163",
    from: "周远",
    tint: "#FFD39D",
    time: "昨天",
    subject: "回复：场地合同盖好章了",
    body: [
      "合同已经盖好章，扫描件在附件里。",
      "原件明天寄出，寄到你们前台可以吗？方便的话把收件电话发我一下。",
    ],
    attachment: { name: "场地合同_已盖章.pdf", size: "2.1 MB" },
  },
  {
    id: "birthday",
    account: "qq",
    from: "妈妈",
    tint: "#F9BFD3",
    time: "昨天",
    subject: "周末回来吃饭吗",
    body: ["你爸买了条大鱼，周六中午做。", "路上不用带东西，早点到就行。"],
  },
];
