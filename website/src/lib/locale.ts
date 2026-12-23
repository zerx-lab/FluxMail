export const locales = ["zh", "en"] as const;

export type Locale = (typeof locales)[number];

/** Serves addresses that name no language and visitors who state no preference. */
export const DEFAULT_LOCALE: Locale = "zh";

export const languageTag: Record<Locale, string> = { zh: "zh-CN", en: "en" };

/** Remembers the language a visitor picked by hand. */
export const LOCALE_COOKIE = "locale";

const isLocale = (value: string | undefined): value is Locale =>
  locales.some((locale) => locale === value);

/** The language in an address such as `/en/help`. */
export function localeOfPath(pathname: string): Locale | undefined {
  const first = pathname.split("/", 2)[1];
  return isLocale(first) ? first : undefined;
}

export const localizePath = (locale: Locale, path: string) =>
  path === "/" ? `/${locale}` : `/${locale}${path}`;

/** The language to open: an earlier choice first, then the order of the visitor's system. */
export function preferredLocale(chosen: string | undefined, acceptLanguage: string | null): Locale {
  if (isLocale(chosen)) return chosen;
  if (!acceptLanguage) return DEFAULT_LOCALE;
  const wanted = acceptLanguage
    .split(",")
    .map((entry) => {
      const [tag = "", ...parameters] = entry.trim().toLowerCase().split(";");
      const quality = parameters.find((parameter) => parameter.trim().startsWith("q="));
      return {
        language: tag.split("-")[0],
        weight: quality ? Number(quality.trim().slice(2)) : 1,
      };
    })
    .filter(({ weight }) => weight > 0)
    .toSorted((a, b) => b.weight - a.weight);
  // Someone who reads neither language is likelier to get by in English.
  return wanted.map(({ language }) => language).find(isLocale) ?? "en";
}
