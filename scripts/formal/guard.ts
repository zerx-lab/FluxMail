// pull_request_target 只在基准树运行本文件。候选提交只作为 Git 对象读取。
import { execFileSync } from "node:child_process";
import { TOML } from "bun";

export function git(...args: string[]) {
  return execFileSync("git", args, { encoding: "utf8", maxBuffer: 32 * 1024 * 1024 });
}

export function protectedPath(path: string) {
  return /^(?:hax\.toml|Taskfile\.yml|\.omp\/RULES\.md)$/.test(path)
    || /^(?:scripts\/formal\/|\.github\/workflows\/formal(?:-baseline)?\.yml|\.omp\/skills\/lean-verify\/)/.test(path)
    || (path.startsWith("proofs/") && !/^proofs\/[^/]+\/[^/]+\/Verification\/.+\.lean$/.test(path));
}

function decision(text: string) {
  const [_, header, body] = /^---\r?\n([\s\S]*?)\r?\n---\r?\n([\s\S]*)$/.exec(text) ?? [];
  if (!header || !/^kind: (?:decision|constraint|preference)\s*$/m.test(header)) return;
  return header.replace(/^verified: .*$/m, "") + "\n" + body;
}

export function targets(text: string): string[] {
  if (!text) return [];
  const { scenario } = TOML.parse(text) as { scenario: Record<string, {include: string[]}> };
  return Object.values(scenario).flatMap(s => s.include);
}

export function compare(paths: string[], base: (p: string) => string, head: (p: string) => string) {
  const review = paths.filter(protectedPath);
  for (const path of paths) {
    if (path.startsWith(".omp/memory/entries/") && decision(base(path)) !== decision(head(path))) review.push(path);
  }
  if (paths.includes("hax.toml")) {
    const current = new Set(targets(head("hax.toml")));
    for (const target of targets(base("hax.toml"))) if (!current.has(target)) review.push(`撤销提取 ${target}`);
  }
  return review;
}

type Review = { user: {login: string}; state: string; commit_id: string; author_association: string };

export function approved(reviews: Review[], sha: string, author: string) {
  const last = new Map<string, Review>();
  for (const review of reviews) {
    if (review.state !== "COMMENTED") last.set(review.user.login, review);
  }
  return [...last.values()].some(r => r.user.login !== author && r.commit_id === sha && r.state === "APPROVED"
    && ["OWNER", "COLLABORATOR", "MEMBER"].includes(r.author_association));
}

export function requireApproval(review: string[], sha: string) {
  if (!review.length) return;
  console.error("需独立审查的变更", JSON.stringify(review));
  if (process.env.GITHUB_ACTIONS && process.env.FORMAL_REQUIRE_APPROVAL !== "true") return;
  const { GITHUB_REPOSITORY, PR_NUMBER, PR_AUTHOR } = process.env;
  if (GITHUB_REPOSITORY && PR_NUMBER && PR_AUTHOR && /^\d+$/.test(PR_NUMBER)) {
    const pages = execFileSync("gh", ["api", "--paginate", "--slurp",
      `repos/${GITHUB_REPOSITORY}/pulls/${PR_NUMBER}/reviews?per_page=100`], {encoding: "utf8"});
    if (approved(JSON.parse(pages).flat(), sha, PR_AUTHOR)) return;
  }
  throw Error("当前提交需独立维护者在 GitHub 批准后重跑检查");
}

export function revision(ref: string) {
  return git("rev-parse", "--verify", "--end-of-options", `${ref}^{commit}`).trim();
}

if (import.meta.main) {
  const [baseRef, headRef] = process.argv.slice(2);
  if (!baseRef || !headRef) throw Error("需要 base 和 head 两个提交");
  const base = revision(baseRef), head = revision(headRef);
  const paths = git("diff", "--no-renames", "--name-only", "-z", base, head, "--").split("\0").filter(Boolean);
  const read = (ref: string) => (path: string) => git("ls-tree", ref, "--", path) ? git("show", `${ref}:${path}`) : "";
  const review = compare(paths, read(base), read(head));
  requireApproval(review, head);
  console.log("基线审查完成", base, head);
}
