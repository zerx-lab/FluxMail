import { faq } from "~/content/faq";
import { featureGroups, securityPoints } from "~/content/features";
import { checkedOn, providers } from "~/content/providers";
import { absolute, platforms, site } from "~/content/site";

const summary = [
  `# ${site.name}`,
  "",
  `> ${site.description}`,
  "",
  `- 类型：邮箱客户端`,
  `- 系统：${platforms.map(({ name }) => name).join("、")}`,
  "- 界面语言：简体中文、英文",
  "- 状态：开发中，安装包会在下载页发布",
];

/** The llms.txt index: what the product is and where each answer lives. */
export function llmsIndex() {
  return [
    ...summary,
    "",
    "## 页面",
    "",
    `- [功能](${absolute("/features")})：收信、整理、发信和保存`,
    `- [隐私与安全](${absolute("/security")})：数据存放位置、拦截跟踪、端到端加密`,
    `- [下载](${absolute("/download")})：各系统的发布状态`,
    `- [帮助](${absolute("/help")})：添加邮箱和常见问题`,
    "",
    "## 添加邮箱",
    "",
    ...providers.map(
      ({ slug, title, covers }) => `- [${title}](${absolute(`/help/${slug}`)})：适用于 ${covers}`,
    ),
    "",
    "## 完整内容",
    "",
    `- [llms-full.txt](${absolute("/llms-full.txt")})：以上页面的全文`,
    "",
  ].join("\n");
}

/** Every page's content in one Markdown document. */
export function llmsFull() {
  return [
    ...summary,
    "",
    "## 功能",
    ...featureGroups.flatMap(({ title, lead, items }) => [
      "",
      `### ${title}`,
      "",
      lead,
      "",
      ...items.map((item) => `- **${item.title}**：${item.text}`),
    ]),
    "",
    "## 隐私与安全",
    "",
    ...securityPoints.map(({ title, text }) => `- **${title}**：${text}`),
    "",
    `## 添加邮箱（核对于 ${checkedOn}）`,
    ...providers.flatMap(({ slug, title, answer, steps, servers, notes, source }) => [
      "",
      `### ${title}？`,
      "",
      answer,
      "",
      ...steps.map((step, index) => `${index + 1}. **${step.title}**：${step.text}`),
      "",
      ...(servers ? [`- 收信：${servers.imap}`, `- 发信：${servers.smtp}`] : []),
      ...notes.map((note) => `- ${note}`),
      `- 页面：${absolute(`/help/${slug}`)}`,
      `- 参考：[${source.label}](${source.url})`,
    ]),
    "",
    "## 常见问题",
    ...faq.flatMap(({ question, answer }) => ["", `### ${question}`, "", answer]),
    "",
  ].join("\n");
}

export const textResponse = (body: string, type = "text/plain") =>
  new Response(body, {
    headers: { "content-type": `${type}; charset=utf-8`, "cache-control": "public, max-age=3600" },
  });
