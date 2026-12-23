import { useCopy } from "~/lib/copy";
import { ButtonLink } from "./button-link";

export function Closing() {
  const { home } = useCopy();
  return (
    <section className="shell flex flex-col items-center py-28 text-center md:py-40">
      <img
        src="/logo.svg"
        alt=""
        width={96}
        height={96}
        loading="lazy"
        className="reveal size-20 md:size-24"
      />
      <h2 className="mt-8 text-title">{home.closing.title}</h2>
      <p className="mt-4 max-w-md text-lg text-muted">{home.closing.text}</p>
      <div className="mt-8">
        <ButtonLink to="/download">{home.get}</ButtonLink>
      </div>
    </section>
  );
}
