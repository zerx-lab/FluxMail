import { useCopy } from "~/lib/copy";
import { ButtonLink } from "./button-link";

export function NotFound() {
  const { notFound } = useCopy();
  return (
    <section className="shell flex min-h-[60svh] flex-col items-start justify-center gap-6 py-24">
      <h1 className="text-title">{notFound.title}</h1>
      <p className="max-w-lg text-lg text-muted">{notFound.text}</p>
      <ButtonLink to="/">{notFound.home}</ButtonLink>
    </section>
  );
}
