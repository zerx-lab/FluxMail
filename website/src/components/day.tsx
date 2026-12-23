import type { ReactNode } from "react";

/** One working day, told through the mail that arrives in it. */
export function Day() {
  return (
    <section aria-labelledby="day" className="shell py-24 md:py-36">
      <h2 id="day" className="max-w-3xl text-title">
        从早上第一封信，到下班前最后一封
      </h2>
      <div className="day relative mt-16 md:mt-24">
        <div
          aria-hidden="true"
          className="absolute inset-y-0 left-0 w-0.5 rounded-full bg-line lg:left-1/2"
        >
          <div className="thread-fill size-full origin-top rounded-full bg-accent" />
        </div>
        <ol className="space-y-24 md:space-y-36">
          <Moment
            time="9:00"
            title="三个邮箱，一次看完"
            text="公司邮箱、QQ 和 163 的新邮件排在同一个列表里。想单独看某一个邮箱，点一下就能切换。"
          >
            <Merged />
          </Moment>
          <Moment
            flip
            time="10:20"
            title="现在没空，就让它明天再来"
            text="报销周五才截止，不用一直占着收件箱。选一个时间，到时候它会重新回到收件箱。"
          >
            <Later />
          </Moment>
          <Moment
            time="14:00"
            title="一份通知，三十个称呼"
            text="写好一封模板，再放进收件人表格。每个人收到的都是写着自己名字的单独邮件，看不到别人的地址。"
          >
            <Letters />
          </Moment>
          <Moment
            flip
            time="17:50"
            title="现在写好，明早八点再发"
            text="下班前写完的邮件，不必在晚上打扰别人。定好时间就可以走，发送之前随时能取消。"
          >
            <Scheduled />
          </Moment>
        </ol>
      </div>
    </section>
  );
}

function Moment(props: {
  time: string;
  title: string;
  text: string;
  flip?: boolean;
  children: ReactNode;
}) {
  return (
    <li className="relative grid items-center gap-8 pl-8 lg:grid-cols-2 lg:gap-28 lg:pl-0">
      <span
        aria-hidden="true"
        className="absolute top-2.5 -left-[0.4375rem] size-4 rounded-full border-[3px] border-accent bg-paper lg:top-1/2 lg:left-1/2 lg:-translate-1/2"
      />
      <div className={`reveal ${props.flip ? "lg:order-2" : ""}`}>
        <p className="text-lg font-medium text-accent tabular-nums">{props.time}</p>
        <h3 className="mt-1 text-2xl leading-snug md:text-3xl">{props.title}</h3>
        <p className="mt-4 max-w-md text-lg text-muted">{props.text}</p>
      </div>
      <div aria-hidden="true" className="reveal min-w-0">
        {props.children}
      </div>
    </li>
  );
}

const panel = "rounded-2xl border border-line bg-card shadow-window";

function Merged() {
  return (
    <div className={`${panel} divide-y divide-line px-5`}>
      {[
        ["aliyun", "财务部 林珊", "十二月报销，周五前交", "09:42"],
        ["netease", "周远", "回复：场地合同盖好章了", "09:31"],
        ["qq", "云桥办公", "你的登录验证码", "08:58"],
      ].map(([icon, from, subject, time]) => (
        <div key={from} className="flex items-center gap-4 py-4">
          <img
            src={`/providers/${icon}.svg`}
            alt=""
            width={24}
            height={24}
            loading="lazy"
            className="size-6"
          />
          <div className="min-w-0 flex-1 leading-6">
            <p className="truncate font-medium">{from}</p>
            <p className="truncate text-sm text-muted">{subject}</p>
          </div>
          <p className="text-sm text-muted tabular-nums">{time}</p>
        </div>
      ))}
    </div>
  );
}

function Later() {
  return (
    <div className="relative pb-20">
      <div className={`${panel} px-5 py-5`}>
        <p className="font-medium">十二月报销，周五前交</p>
        <p className="mt-1 text-sm text-muted">财务部 林珊</p>
      </div>
      <div className={`${panel} absolute top-14 right-4 w-52 p-1.5 md:right-8`}>
        {["今天晚些时候", "明天上午", "下周"].map((choice) => (
          <p
            key={choice}
            className={`rounded-xl px-4 py-2.5 leading-6 ${choice === "明天上午" ? "bg-accent text-on-accent" : ""}`}
          >
            {choice}
          </p>
        ))}
      </div>
    </div>
  );
}

const letters = [
  { name: "王老师", pose: "-translate-x-6 -rotate-6 md:-translate-x-14" },
  { name: "李经理", pose: "translate-x-6 rotate-5 md:translate-x-14" },
  { name: "赵姐", pose: "translate-y-6 -rotate-1" },
];

function Letters() {
  return (
    <div className="fan grid place-items-center py-8">
      {letters.map(({ name, pose }) => (
        <div
          key={name}
          className={`${panel} col-start-1 row-start-1 w-64 px-6 py-6 md:w-72 ${pose}`}
        >
          <p>
            <span className="rounded-md bg-wash px-1.5 py-0.5 font-medium text-accent">{name}</span>
            ，您好：
          </p>
          <p className="mt-3 text-sm leading-6 text-muted">
            年终答谢会定在本月 30 日下午两点，地点在一楼礼堂，请您准时参加。
          </p>
        </div>
      ))}
    </div>
  );
}

function Scheduled() {
  return (
    <div className={`${panel} p-6`}>
      <p className="font-medium">周报：第 52 周</p>
      <p className="mt-1 text-sm text-muted">收件人：陈主任</p>
      <div className="mt-6 flex items-center justify-between gap-4 rounded-xl bg-sunken px-5 py-4">
        <div>
          <p className="text-sm text-muted">明天</p>
          <p className="text-3xl leading-tight font-semibold tabular-nums">08:00</p>
        </div>
        <p className="rounded-lg bg-accent px-4 py-2 text-sm font-medium text-on-accent">
          定时发送
        </p>
      </div>
    </div>
  );
}
