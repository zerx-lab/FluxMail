import { checkedOn, providerFacts } from "~/content/providers";
import { absolute, site } from "~/content/site";
import { copyFor } from "./copy";
import { DEFAULT_LOCALE, type Locale, localeOfPath, localizePath } from "./locale";

/** `/en/llms.txt` is English; without a language the file is in the default one. */
export const localeOfRequest = (request: Request) =>
  localeOfPath(new URL(request.url).pathname) ?? DEFAULT_LOCALE;

const summary = (locale: Locale) => {
  const { home, llms } = copyFor(locale);
  return [
    `# ${site.name}`,
    "",
    `> ${home.meta.description}`,
    "",
    ...llms.facts.map((fact) => `- ${fact}`),
  ];
};

/** The llms.txt index: what the product is and where each answer lives. */
export function llmsIndex(locale: Locale) {
  const { nav, features, security, download, help, guides, guide, llms } = copyFor(locale);
  const link = (path: string) => absolute(localizePath(locale, path));
  return [
    ...summary(locale),
    "",
    `## ${llms.pages}`,
    "",
    `- [${nav.features}](${link("/features")}): ${features.meta.description}`,
    `- [${nav.security}](${link("/security")}): ${security.meta.description}`,
    `- [${nav.download}](${link("/download")}): ${download.meta.description}`,
    `- [${nav.help}](${link("/help")}): ${help.meta.description}`,
    "",
    `## ${nav.addMailbox}`,
    "",
    ...guides.map(
      ({ slug, title, covers }) =>
        `- [${title}](${link(`/help/${slug}`)}): ${guide.covers(covers)}`,
    ),
    "",
    "## Optional",
    "",
    `- [llms-full.txt](${link("/llms-full.txt")}): ${llms.full}`,
    "",
  ].join("\n");
}

/** Every page's content in one Markdown document. */
export function llmsFull(locale: Locale) {
  const { nav, features, security, help, guides, guide } = copyFor(locale);
  return [
    ...summary(locale),
    "",
    `## ${features.title}`,
    ...features.groups.flatMap(({ title, lead, items }) => [
      "",
      `### ${title}`,
      "",
      lead,
      "",
      ...items.map((item) => `- **${item.title}**: ${item.text}`),
    ]),
    "",
    `## ${security.title}`,
    "",
    ...[...security.points, ...security.details].map(
      ({ title, text }) => `- **${title}**: ${text}`,
    ),
    "",
    `## ${nav.addMailbox}`,
    "",
    `${guide.checked}: ${checkedOn}`,
    ...guides.flatMap((entry) => {
      const { servers, source } = providerFacts(entry, locale);
      return [
        "",
        `### ${entry.title}`,
        "",
        entry.answer,
        "",
        ...entry.steps.map((step, index) => `${index + 1}. **${step.title}**: ${step.text}`),
        "",
        ...(servers
          ? [`- ${guide.imap}: ${servers.imap}`, `- ${guide.smtp}: ${servers.smtp}`]
          : []),
        ...entry.notes.map((note) => `- ${note}`),
        `- ${guide.source}: [${entry.source}](${source})`,
      ];
    }),
    "",
    `## ${help.faqTitle}`,
    ...help.faq.flatMap(({ question, answer }) => ["", `### ${question}`, "", answer]),
    "",
  ].join("\n");
}

export const textResponse = (body: string, type = "text/plain") =>
  new Response(body, {
    headers: { "content-type": `${type}; charset=utf-8`, "cache-control": "public, max-age=3600" },
  });
