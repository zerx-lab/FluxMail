import { expect, test } from "vitest";
import { localeOfPath, localizePath, preferredLocale } from "./locale";

test.each([
  ["zh-CN,zh;q=0.9,en;q=0.8", "zh"],
  ["zh-Hant-TW", "zh"],
  ["en-US,en;q=0.9,zh-CN;q=0.8", "en"],
  ["en;q=0.5, zh-CN;q=0.9", "zh"],
  ["fr-FR,fr;q=0.9,zh;q=0.4", "zh"],
  ["zh;q=0,en;q=0.1", "en"],
  ["ja-JP,ja;q=0.9", "en"],
  ["*", "en"],
  [null, "zh"],
])("Accept-Language %s opens %s", (header, locale) => {
  expect(preferredLocale(undefined, header)).toBe(locale);
});

test("an earlier choice wins over the system, a broken one does not", () => {
  expect(preferredLocale("en", "zh-CN")).toBe("en");
  expect(preferredLocale("klingon", "zh-CN")).toBe("zh");
});

test.each([
  ["/", undefined],
  ["/zh", "zh"],
  ["/en/help/qq", "en"],
  ["/english", undefined],
  ["//en", undefined],
])("localeOfPath(%s) is %s", (path, locale) => {
  expect(localeOfPath(path)).toBe(locale);
});

test("the home page has no trailing slash", () => {
  expect(localizePath("en", "/")).toBe("/en");
  expect(localizePath("zh", "/help/qq")).toBe("/zh/help/qq");
});
