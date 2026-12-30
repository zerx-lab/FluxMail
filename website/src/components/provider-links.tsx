import { Link } from "@tanstack/react-router";
import { providerFacts } from "~/content/providers";
import { copyFor, useLocale } from "~/lib/copy";
import { AppIcon } from "./app-icon";

/** Every mailbox with a setup guide. */
export function ProviderLinks() {
  const locale = useLocale();
  return (
    <ul className="grid gap-px overflow-hidden rounded-2xl border border-line bg-line shadow-window sm:grid-cols-2 lg:grid-cols-4">
      {copyFor(locale).guides.map((guide, index) => (
        <li key={guide.slug} className="bg-card">
          <Link
            to="/help/$provider"
            params={{ provider: guide.slug }}
            className="group flex h-full flex-col px-6 py-6 transition-colors -outline-offset-2 hover:bg-wash/55"
          >
            <span className="flex items-start justify-between gap-4">
              <span className="grid size-12 place-items-center rounded-xl border border-line bg-paper shadow-[inset_0_1px_0_var(--key-top)]">
                <img
                  src={`/providers/${providerFacts(guide, locale).icon}.svg`}
                  alt=""
                  width={28}
                  height={28}
                  loading="lazy"
                  className="size-7 transition-transform duration-300 ease-settle motion-safe:group-hover:-translate-y-1"
                />
              </span>
              <span className="font-mono text-[0.6875rem] tracking-[0.12em] text-muted tabular-nums">
                {String(index + 1).padStart(2, "0")}
              </span>
            </span>
            <span className="mt-5 flex items-center justify-between gap-4">
              <span className="text-lg font-medium">{guide.name}</span>
              <AppIcon
                name="arrowRight"
                size={16}
                className="text-muted transition-all duration-300 ease-settle group-hover:translate-x-0.5 group-hover:text-accent"
              />
            </span>
            <span className="mt-1 text-sm leading-6 text-muted">{guide.covers}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}
