import { Link } from "@tanstack/react-router";
import { providers } from "~/content/providers";

/** Every mailbox with a setup guide. */
export function ProviderLinks() {
  return (
    <ul className="grid gap-px overflow-hidden rounded-2xl border border-line bg-line sm:grid-cols-2 lg:grid-cols-4">
      {providers.map(({ slug, name, icon, covers }) => (
        <li key={slug} className="bg-card">
          <Link
            to="/help/$provider"
            params={{ provider: slug }}
            className="group flex h-full flex-col px-6 py-7 -outline-offset-2 transition-colors hover:bg-sunken"
          >
            <img
              src={`/providers/${icon}.svg`}
              alt=""
              width={32}
              height={32}
              loading="lazy"
              className="size-8 transition-transform duration-300 ease-settle motion-safe:group-hover:-translate-y-1"
            />
            <span className="mt-5 text-lg font-medium">{name}</span>
            <span className="mt-1 text-sm leading-6 text-muted">{covers}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}
