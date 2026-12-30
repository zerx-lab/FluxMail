import type { ReactNode } from "react";
import type { Copy, TextItem } from "~/content/copy";
import { useCopy } from "~/lib/copy";
import { SectionHead } from "./section-head";

type DayCopy = Copy["day"];

/** One working day, told through the mail that arrives in it. */
export function Day() {
  const { day } = useCopy();
  return (
    <section
      id="day"
      data-chapter="day"
      aria-labelledby="day-title"
      className="shell py-24 md:py-32"
    >
      <SectionHead index="01" id="day-title" title={day.title} />
      <div className="day relative mt-16 md:mt-24">
        <div
          aria-hidden="true"
          className="absolute inset-y-0 left-0 w-0.5 rounded-full bg-line lg:left-1/2"
        >
          <div className="thread-fill size-full origin-top rounded-full bg-accent" />
        </div>
        <ol className="space-y-24 md:space-y-36">
          <Moment index="01" time="9:00" copy={day.merged}>
            <Merged rows={day.merged.rows} />
          </Moment>
          <Moment flip index="02" time="10:20" copy={day.later}>
            <Later copy={day.later} />
          </Moment>
          <Moment index="03" time="14:00" copy={day.letters}>
            <Letters copy={day.letters} />
          </Moment>
          <Moment flip index="04" time="17:50" copy={day.scheduled}>
            <Scheduled copy={day.scheduled} />
          </Moment>
        </ol>
      </div>
    </section>
  );
}

function Moment(props: {
  index: string;
  time: string;
  copy: TextItem;
  flip?: boolean;
  children: ReactNode;
}) {
  return (
    <li className="relative grid items-center gap-8 pl-8 lg:grid-cols-2 lg:gap-24 lg:pl-0">
      <span
        aria-hidden="true"
        className="absolute top-2.5 -left-[0.4375rem] size-4 rounded-full border-[3px] border-accent bg-paper lg:top-1/2 lg:left-1/2 lg:-translate-1/2"
      />
      <div className={`reveal ${props.flip ? "lg:order-2" : ""}`}>
        <p className="flex items-center gap-3 font-mono text-xs tracking-[0.16em] uppercase">
          <span className="text-accent tabular-nums">{props.index}</span>
          <span aria-hidden="true" className="h-px w-6 bg-line" />
          <span className="text-muted tabular-nums">{props.time}</span>
        </p>
        <h3 className="mt-3 text-2xl leading-snug md:text-3xl">{props.copy.title}</h3>
        <p className="mt-4 max-w-md text-lg text-muted">{props.copy.text}</p>
      </div>
      <figure aria-hidden="true" className={`reveal min-w-0 ${props.flip ? "lg:order-1" : ""}`}>
        <div className="mock-stage relative rounded-3xl border border-line p-5 md:p-7">
          {props.children}
        </div>
        <figcaption className="mt-3 flex items-center justify-between gap-4 px-1 font-mono text-[0.6875rem] tracking-[0.14em] text-muted uppercase">
          <span>{props.copy.title}</span>
          <span className="tabular-nums">{props.time}</span>
        </figcaption>
      </figure>
    </li>
  );
}

const panel = "rounded-2xl border border-line bg-card shadow-window";

function Merged({ rows }: { rows: DayCopy["merged"]["rows"] }) {
  return (
    <div className={`${panel} divide-y divide-line px-5`}>
      {rows.map(({ icon, from, subject, time }) => (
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

function Later({ copy }: { copy: DayCopy["later"] }) {
  return (
    <div className="relative pb-20">
      <div className={`${panel} px-5 py-5`}>
        <p className="font-medium">{copy.subject}</p>
        <p className="mt-1 text-sm text-muted">{copy.from}</p>
      </div>
      <div className={`${panel} absolute top-14 right-4 w-52 p-1.5 md:right-8`}>
        {copy.choices.map((choice, index) => (
          <p
            key={choice}
            className={`rounded-xl px-4 py-2.5 leading-6 ${index === 1 ? "bg-accent text-on-accent" : ""}`}
          >
            {choice}
          </p>
        ))}
      </div>
    </div>
  );
}

const poses = [
  "-translate-x-3 -rotate-6 sm:-translate-x-6 md:-translate-x-14",
  "translate-x-3 rotate-5 sm:translate-x-6 md:translate-x-14",
  "translate-y-6 -rotate-1",
];

function Letters({ copy }: { copy: DayCopy["letters"] }) {
  return (
    <div className="fan grid place-items-center py-8">
      {copy.names.map((name, index) => (
        <div
          key={name}
          className={`${panel} col-start-1 row-start-1 w-52 px-6 py-6 sm:w-64 md:w-72 ${poses[index]}`}
        >
          <p>
            {copy.greeting[0]}
            <span className="rounded-md bg-wash px-1.5 py-0.5 font-medium text-accent">{name}</span>
            {copy.greeting[1]}
          </p>
          <p className="mt-3 text-sm leading-6 text-muted">{copy.body}</p>
        </div>
      ))}
    </div>
  );
}

function Scheduled({ copy }: { copy: DayCopy["scheduled"] }) {
  return (
    <div className={`${panel} p-6`}>
      <p className="font-medium">{copy.subject}</p>
      <p className="mt-1 text-sm text-muted">{copy.to}</p>
      <div className="mt-6 flex items-center justify-between gap-4 rounded-xl bg-sunken px-5 py-4">
        <div>
          <p className="text-sm text-muted">{copy.day}</p>
          <p className="text-3xl leading-tight font-semibold tabular-nums">{copy.time}</p>
        </div>
        <p className="rounded-lg bg-accent px-4 py-2 text-sm font-medium text-on-accent">
          {copy.button}
        </p>
      </div>
    </div>
  );
}
