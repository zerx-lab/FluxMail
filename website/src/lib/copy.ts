import { useRouteContext } from "@tanstack/react-router";
import type { Copy } from "~/content/copy";
import { en } from "~/content/en";
import { zh } from "~/content/zh";
import type { Locale } from "./locale";

const copies: Record<Locale, Copy> = { zh, en };

export const copyFor = (locale: Locale) => copies[locale];

export const useLocale = (): Locale =>
  useRouteContext({ from: "__root__", select: ({ locale }) => locale });

/** The site's text in the language of this page. */
export const useCopy = () => copyFor(useLocale());
