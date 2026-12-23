import { Link } from "@tanstack/react-router";
import { providers } from "~/content/providers";

const linkClass = "text-muted hover:text-ink";

export function SiteFooter() {
  return (
    <footer className="border-t border-line">
      <div className="shell grid gap-10 py-14 text-[0.9375rem] md:grid-cols-[1.4fr_1fr_2fr]">
        <div>
          <p className="flex items-center gap-2.5 text-lg font-semibold">
            <img src="/logo.svg" alt="" width={28} height={28} loading="lazy" />
            FluxMail
          </p>
          <p className="mt-3 text-muted">所有邮箱，一处处理。</p>
        </div>
        <nav aria-label="产品">
          <p className="font-medium">产品</p>
          <ul className="mt-3 space-y-2">
            <li>
              <Link to="/features" className={linkClass}>
                功能
              </Link>
            </li>
            <li>
              <Link to="/security" className={linkClass}>
                隐私与安全
              </Link>
            </li>
            <li>
              <Link to="/download" className={linkClass}>
                下载
              </Link>
            </li>
          </ul>
        </nav>
        <nav aria-label="添加邮箱">
          <p className="font-medium">添加邮箱</p>
          <ul className="mt-3 grid grid-cols-2 gap-x-6 gap-y-2">
            {providers.map(({ slug, name }) => (
              <li key={slug}>
                <Link to="/help/$provider" params={{ provider: slug }} className={linkClass}>
                  {name}
                </Link>
              </li>
            ))}
          </ul>
        </nav>
      </div>
      <p className="shell pb-10 text-sm text-muted">
        © FluxMail。文中提到的邮箱名称和标志归各自所有者所有。
      </p>
    </footer>
  );
}
