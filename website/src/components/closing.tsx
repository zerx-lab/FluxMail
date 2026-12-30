import { platformLine } from "~/content/site";
import { useCopy } from "~/lib/copy";
import { ButtonLink } from "./button-link";

export function Closing() {
  const { home } = useCopy();
  return (
    <section className="shell pt-6 pb-20 md:pb-24">
      <div className="closing-panel relative overflow-hidden rounded-[2rem] bg-accent px-6 py-20 text-center text-on-accent md:py-28">
        <div className="relative z-10 flex flex-col items-center">
          <div className="reveal grid size-20 place-items-center rounded-2xl border border-on-accent/15 bg-on-accent/10 shadow-[inset_0_1px_0_var(--key-top)] md:size-24">
            <img
              src="/logo.svg"
              alt=""
              width={60}
              height={60}
              loading="lazy"
              className="size-14 md:size-16"
            />
          </div>
          <h2 className="reveal mt-8 max-w-3xl text-title">{home.closing.title}</h2>
          <p className="reveal mt-4 max-w-xl text-lg opacity-85">{home.closing.text}</p>
          <div className="reveal mt-8 flex flex-wrap justify-center gap-3">
            <ButtonLink to="/download" look="invert">
              {home.get}
            </ButtonLink>
            <ButtonLink to="/features" look="invertQuiet">
              {home.explore}
            </ButtonLink>
          </div>
          <p className="reveal mt-7 font-mono text-xs tracking-[0.14em] uppercase opacity-70">
            {platformLine}
          </p>
        </div>
      </div>
    </section>
  );
}
