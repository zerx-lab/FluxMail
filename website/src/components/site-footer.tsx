import { Link } from "@tanstack/react-router";
import { useCopy } from "~/lib/copy";

const linkClass = "text-muted hover:text-ink";

export function SiteFooter() {
  const { nav, slogan, guides } = useCopy();
  return (
    <footer className="border-t border-line">
      <div className="shell grid gap-10 py-14 text-[0.9375rem] md:grid-cols-[1.4fr_1fr_2fr]">
        <div>
          <p className="flex items-center gap-2.5 text-lg font-semibold">
            <img src="/logo.svg" alt="" width={28} height={28} loading="lazy" />
            FluxMail
          </p>
          <p className="mt-3 text-muted">{slogan}</p>
        </div>
        <nav aria-label={nav.product}>
          <p className="font-medium">{nav.product}</p>
          <ul className="mt-3 space-y-2">
            <li>
              <Link to="/features" className={linkClass}>
                {nav.features}
              </Link>
            </li>
            <li>
              <Link to="/security" className={linkClass}>
                {nav.security}
              </Link>
            </li>
            <li>
              <Link to="/download" className={linkClass}>
                {nav.download}
              </Link>
            </li>
            <li>
              <Link to="/privacy" className={linkClass}>
                {nav.policy}
              </Link>
            </li>
          </ul>
        </nav>
        <nav aria-label={nav.addMailbox}>
          <p className="font-medium">{nav.addMailbox}</p>
          <ul className="mt-3 grid grid-cols-2 gap-x-6 gap-y-2">
            {guides.map(({ slug, name }) => (
              <li key={slug}>
                <Link to="/help/$provider" params={{ provider: slug }} className={linkClass}>
                  {name}
                </Link>
              </li>
            ))}
          </ul>
        </nav>
      </div>
      <p className="shell pb-10 text-sm text-muted">© FluxMail · {nav.trademarks}</p>
    </footer>
  );
}
