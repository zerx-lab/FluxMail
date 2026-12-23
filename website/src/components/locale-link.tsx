import { useLocation } from "@tanstack/react-router";
import { useLocale } from "~/lib/copy";
import { languageTag, LOCALE_COOKIE, localizePath } from "~/lib/locale";

const names = { zh: "中文", en: "English" };

/** Opens this page in the other language, which `/` then opens from now on. */
export function LocaleLink({ className }: { className: string }) {
  const other = useLocale() === "zh" ? "en" : "zh";
  const path = useLocation({ select: ({ pathname }) => pathname });
  return (
    <a
      href={localizePath(other, path)}
      hrefLang={languageTag[other]}
      lang={languageTag[other]}
      onClick={() => {
        document.cookie = `${LOCALE_COOKIE}=${other}; path=/; max-age=31536000; samesite=lax`;
      }}
      className={className}
    >
      {names[other]}
    </a>
  );
}
