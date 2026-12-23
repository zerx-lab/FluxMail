import { Link } from "@tanstack/react-router";
import { useRef } from "react";
import { useCopy } from "~/lib/copy";
import { LocaleLink } from "./locale-link";

const pages = [
  { to: "/features", label: "features" },
  { to: "/security", label: "security" },
  { to: "/help", label: "help" },
] as const;

const linkClass =
  "press rounded-lg px-3.5 py-2 text-[0.9375rem] text-muted hover:text-ink data-[status=active]:text-ink";

const menuClass = "press rounded-xl px-4 py-3 text-lg hover:bg-sunken";

export function SiteHeader() {
  const menu = useRef<HTMLDivElement>(null);
  const { nav } = useCopy();
  return (
    <header className="site-header sticky top-0 z-40 border-b border-line bg-paper/93 backdrop-blur-xl">
      <div className="shell flex h-16 items-center gap-2">
        <Link to="/" className="mr-auto flex items-center gap-2.5 rounded-lg text-lg font-semibold">
          <img src="/logo.svg" alt="" width={30} height={30} />
          FluxMail
        </Link>
        <nav aria-label={nav.main} className="hidden md:flex">
          {pages.map(({ to, label }) => (
            <Link key={to} to={to} className={linkClass}>
              {nav[label]}
            </Link>
          ))}
        </nav>
        <LocaleLink className={`${linkClass} max-md:hidden`} />
        <Link
          to="/download"
          className="press ml-2 rounded-lg bg-accent px-4 py-2 text-[0.9375rem] font-medium text-on-accent hover:bg-accent-strong"
        >
          {nav.download}
        </Link>
        <button
          type="button"
          popoverTarget="site-menu"
          aria-label={nav.openMenu}
          className="press -mr-2 grid size-11 place-items-center rounded-lg md:hidden"
        >
          <svg width="22" height="22" viewBox="0 0 22 22" aria-hidden="true">
            <path
              d="M3 7h16M3 15h16"
              stroke="currentColor"
              strokeWidth="1.8"
              strokeLinecap="round"
            />
          </svg>
        </button>
      </div>
      <div
        ref={menu}
        id="site-menu"
        popover="auto"
        className="inset-x-4 top-[4.5rem] m-0 w-auto rounded-2xl border border-line bg-card p-2 text-ink shadow-window"
      >
        <nav aria-label={nav.menu} className="flex flex-col">
          {pages.map(({ to, label }) => (
            <Link
              key={to}
              to={to}
              onClick={() => menu.current?.hidePopover()}
              className={menuClass}
            >
              {nav[label]}
            </Link>
          ))}
          <LocaleLink className={`${menuClass} text-muted`} />
        </nav>
      </div>
    </header>
  );
}
