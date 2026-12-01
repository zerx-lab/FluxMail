// Pure logic of the FluxMail project-memory extension: parsing, health checks,
// anchor matching and prompt classification. No omp API in here, so it can be
// exercised with a plain fixture directory.
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { isAbsolute, join, normalize, relative, sep } from "node:path";

export const KINDS = ["decision", "constraint", "gotcha", "preference", "fact"] as const;
export type Kind = (typeof KINDS)[number];

export const TTL_DEFAULTS: Record<Kind, number> = {
	preference: 365,
	decision: 180,
	constraint: 120,
	gotcha: 90,
	fact: 60,
};

export const MAX_ENTRIES = 40;
export const MAX_BODY_LINES = 30;
export const MEMORY_DIR = ".omp/memory";

const KEBAB = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const DATE = /^\d{4}-\d{2}-\d{2}$/;
const INDEX_LINE = /^- \[([^\]]+)\]\(entries\/([^)]+)\.md\) · (\S+) · (.+)$/;

export type IssueCode =
	| "index-missing"
	| "index-malformed"
	| "index-duplicate"
	| "index-missing-entry"
	| "entry-unindexed"
	| "id-mismatch"
	| "invalid-field"
	| "entry-too-long"
	| "summary-mismatch"
	| "kind-mismatch"
	| "stale"
	| "anchor-missing"
	| "anchor-changed"
	| "over-cap";

export interface Issue {
	code: IssueCode;
	id?: string;
	message: string;
	action: string;
}

export interface IndexLine {
	id: string;
	kind: string;
	summary: string;
	line: number;
}

export interface Entry {
	/** Filename stem; the identity of the entry. */
	stem: string;
	kind?: Kind;
	summary?: string;
	anchors: string[];
	verified?: string;
	ttlDays?: number;
}

export interface Loaded {
	/** False when the repo has no memory directory at all. */
	present: boolean;
	index: IndexLine[];
	entries: Entry[];
	/** Structural problems only (no clock, no git). */
	issues: Issue[];
}

// ── dates ───────────────────────────────────────────────────────────────────

export function isoDate(d: Date): string {
	const mm = String(d.getMonth() + 1).padStart(2, "0");
	const dd = String(d.getDate()).padStart(2, "0");
	return `${d.getFullYear()}-${mm}-${dd}`;
}

function isValidDate(s: string): boolean {
	if (!DATE.test(s)) return false;
	const t = Date.parse(`${s}T00:00:00Z`);
	return Number.isFinite(t) && new Date(t).toISOString().slice(0, 10) === s;
}

export function addDays(date: string, days: number): string {
	return new Date(Date.parse(`${date}T00:00:00Z`) + days * 86_400_000).toISOString().slice(0, 10);
}

// ── parsing ─────────────────────────────────────────────────────────────────

/** `---` fenced `key: value` lines; the value is everything after the first colon. */
export function parseFrontmatter(text: string): { fields: Map<string, string>; bodyLines: number } | undefined {
	const lines = text.replace(/\r\n/g, "\n").split("\n");
	if (lines[0]?.trim() !== "---") return undefined;
	const end = lines.indexOf("---", 1);
	if (end < 0) return undefined;
	const fields = new Map<string, string>();
	for (const line of lines.slice(1, end)) {
		const colon = line.indexOf(":");
		if (colon <= 0) continue;
		fields.set(line.slice(0, colon).trim(), line.slice(colon + 1).trim());
	}
	const body = lines.slice(end + 1);
	while (body.length > 0 && body[body.length - 1]?.trim() === "") body.pop();
	return { fields, bodyLines: body.length };
}

/** `[a, b]` or `[]`; anything else is invalid. */
function parseList(value: string): string[] | undefined {
	if (!value.startsWith("[") || !value.endsWith("]")) return undefined;
	const inner = value.slice(1, -1).trim();
	if (inner === "") return [];
	return inner.split(",").map(s => s.trim());
}

/** Repo-relative anchor without `./` or trailing `/`; undefined when unusable. */
export function normalizeAnchor(anchor: string): string | undefined {
	let a = anchor.trim().replace(/^\.\//, "").replace(/\/+$/, "");
	if (a === "" || isAbsolute(a) || a.includes("\\")) return undefined;
	a = normalize(a);
	if (a === ".." || a.startsWith(`..${sep}`) || a === ".") return undefined;
	return a;
}

function entryFiles(dir: string): string[] {
	try {
		return readdirSync(dir)
			.filter(f => f.endsWith(".md"))
			.sort();
	} catch {
		return [];
	}
}

function readText(path: string): string | undefined {
	try {
		return readFileSync(path, "utf8");
	} catch {
		return undefined;
	}
}

function parseEntry(stem: string, text: string, issues: Issue[]): Entry {
	const entry: Entry = { stem, anchors: [] };
	const bad = (message: string) =>
		issues.push({ code: "invalid-field", id: stem, message, action: "修正条目 frontmatter" });

	if (!KEBAB.test(stem)) bad("文件名不是 kebab-case");
	const fm = parseFrontmatter(text);
	if (!fm) {
		bad("缺少 `---` 包围的 frontmatter");
		return entry;
	}
	const { fields } = fm;

	const id = fields.get("id");
	if (id === undefined || id === "") bad("缺少 id");
	else if (id !== stem) {
		issues.push({
			code: "id-mismatch",
			id: stem,
			message: `frontmatter id「${id}」≠ 文件名「${stem}」`,
			action: "让 id 与文件名一致(同时改索引)",
		});
	}

	const kind = fields.get("kind");
	if (kind === undefined || kind === "") bad("缺少 kind");
	else if (!(KINDS as readonly string[]).includes(kind)) bad(`kind「${kind}」不在 ${KINDS.join("|")} 中`);
	else entry.kind = kind as Kind;

	const summary = fields.get("summary");
	if (summary === undefined || summary === "") bad("缺少 summary");
	else entry.summary = summary;

	const anchors = fields.get("anchors");
	if (anchors === undefined) bad("缺少 anchors(无锚点写 `anchors: []`)");
	else {
		const list = parseList(anchors);
		if (!list) bad("anchors 必须是行内列表,如 `[a, b]` 或 `[]`");
		else {
			for (const raw of list) {
				const a = normalizeAnchor(raw);
				if (a === undefined) bad(`anchor「${raw}」不是仓库内相对路径`);
				else entry.anchors.push(a);
			}
		}
	}

	const verified = fields.get("verified");
	if (verified === undefined || verified === "") bad("缺少 verified");
	else if (!isValidDate(verified)) bad(`verified「${verified}」不是有效的 YYYY-MM-DD`);
	else entry.verified = verified;

	const ttl = fields.get("ttl_days");
	if (ttl !== undefined) {
		if (/^[1-9]\d*$/.test(ttl)) entry.ttlDays = Number(ttl);
		else bad(`ttl_days「${ttl}」不是正整数`);
	}

	if (fm.bodyLines > MAX_BODY_LINES) {
		issues.push({
			code: "entry-too-long",
			id: stem,
			message: `正文 ${fm.bodyLines} 行,超过 ${MAX_BODY_LINES}`,
			action: "精简或拆成多条(一条一事)",
		});
	}
	return entry;
}

function parseIndex(text: string, issues: Issue[]): IndexLine[] {
	const out: IndexLine[] = [];
	const seen = new Set<string>();
	text.replace(/\r\n/g, "\n")
		.split("\n")
		.forEach((raw, i) => {
			if (!raw.startsWith("- [")) return;
			const m = INDEX_LINE.exec(raw);
			if (!m || m[1] !== m[2]) {
				issues.push({
					code: "index-malformed",
					message: `INDEX.md 第 ${i + 1} 行格式不符: ${raw.slice(0, 80)}`,
					action: "改为 `- [<id>](entries/<id>.md) · <kind> · <summary>`",
				});
				return;
			}
			const [, id = "", , kind = "", summary = ""] = m;
			if (seen.has(id)) {
				issues.push({
					code: "index-duplicate",
					id,
					message: "INDEX.md 中重复出现",
					action: "删除重复行",
				});
				return;
			}
			seen.add(id);
			out.push({ id, kind, summary: summary.trim(), line: i + 1 });
		});
	return out;
}

/** Reads the memory directory and returns its structural problems. */
export function loadMemory(root: string): Loaded {
	const dir = join(root, MEMORY_DIR);
	const entriesDir = join(dir, "entries");
	const issues: Issue[] = [];
	const files = entryFiles(entriesDir);
	const indexText = readText(join(dir, "INDEX.md"));

	if (indexText === undefined && files.length === 0) {
		return { present: existsSync(dir), index: [], entries: [], issues };
	}

	const entries: Entry[] = [];
	for (const file of files) {
		const text = readText(join(entriesDir, file));
		const stem = file.slice(0, -".md".length);
		if (text === undefined) {
			issues.push({ code: "invalid-field", id: stem, message: "条目文件不可读", action: "修复或删除该条目" });
			entries.push({ stem, anchors: [] });
			continue;
		}
		entries.push(parseEntry(stem, text, issues));
	}

	let index: IndexLine[] = [];
	if (indexText === undefined) {
		issues.push({
			code: "index-missing",
			message: "存在条目但缺少 .omp/memory/INDEX.md",
			action: "重建索引(每条一行)",
		});
	} else {
		index = parseIndex(indexText, issues);
	}

	if (indexText !== undefined) {
		const stems = new Set(files.map(f => f.slice(0, -".md".length)));
		const indexed = new Map(index.map(l => [l.id, l]));
		for (const line of index) {
			if (!stems.has(line.id)) {
				issues.push({
					code: "index-missing-entry",
					id: line.id,
					message: `索引指向的 entries/${line.id}.md 不存在`,
					action: "删除该索引行,或补建条目",
				});
			}
		}
		for (const entry of entries) {
			const line = indexed.get(entry.stem);
			if (!line) {
				issues.push({
					code: "entry-unindexed",
					id: entry.stem,
					message: "条目未出现在 INDEX.md",
					action: "补上索引行,或删除该条目",
				});
				continue;
			}
			if (entry.summary !== undefined && entry.summary !== line.summary) {
				issues.push({
					code: "summary-mismatch",
					id: entry.stem,
					message: `索引摘要与条目 summary 不一致(索引:「${line.summary}」;条目:「${entry.summary}」)`,
					action: "以正确者为准,两处改成同一文本",
				});
			}
			if (entry.kind !== undefined && entry.kind !== line.kind) {
				issues.push({
					code: "kind-mismatch",
					id: entry.stem,
					message: `索引 kind「${line.kind}」≠ 条目 kind「${entry.kind}」`,
					action: "两处改成同一 kind",
				});
			}
		}
	}

	if (entries.length > MAX_ENTRIES) {
		issues.push({
			code: "over-cap",
			message: `共 ${entries.length} 条,超过上限 ${MAX_ENTRIES}`,
			action: "合并相近条目,或删除价值最低者",
		});
	}
	return { present: true, index, entries, issues };
}

// ── health check ────────────────────────────────────────────────────────────

export interface HealthOptions {
	root: string;
	/** `YYYY-MM-DD`, local calendar day. */
	today: string;
	/** Date (`%cs`) of the newest commit touching `anchor`, outside `.omp/memory`. */
	lastCommitDate?: (anchor: string) => Promise<string | undefined>;
}

export async function healthIssues(opts: HealthOptions): Promise<Issue[]> {
	const loaded = loadMemory(opts.root);
	const issues = [...loaded.issues];

	const anchorChecks: Promise<void>[] = [];
	for (const entry of loaded.entries) {
		const { verified } = entry;
		if (verified !== undefined) {
			const ttl = entry.ttlDays ?? (entry.kind ? TTL_DEFAULTS[entry.kind] : undefined);
			if (ttl !== undefined) {
				const expires = addDays(verified, ttl);
				if (expires < opts.today) {
					issues.push({
						code: "stale",
						id: entry.stem,
						message: `verified ${verified} + ${ttl} 天 = ${expires} 已过期`,
						action: "对照代码重新核实:仍成立则把 verified 改为今天;已变则更新;无法核实则删除",
					});
				}
			}
		}
		for (const anchor of entry.anchors) {
			if (!existsSync(join(opts.root, anchor))) {
				issues.push({
					code: "anchor-missing",
					id: entry.stem,
					message: `锚点 ${anchor} 不存在`,
					action: "更新 anchors(文件被移动/重命名)或删除该条目(对象已消失)",
				});
				continue;
			}
			const lookup = opts.lastCommitDate;
			if (verified === undefined || lookup === undefined) continue;
			anchorChecks.push(
				lookup(anchor).then(date => {
					if (date !== undefined && date > verified) {
						issues.push({
							code: "anchor-changed",
							id: entry.stem,
							message: `锚点 ${anchor} 在 ${date} 有提交,晚于 verified ${verified}`,
							action: "核对改动是否影响结论:无影响则把 verified 改为今天;有影响则更新或删除",
						});
					}
				}),
			);
		}
	}
	await Promise.all(anchorChecks);
	return issues;
}

export function formatIssues(issues: readonly Issue[]): string {
	return issues
		.map(i => `- \`${i.code}\`${i.id ? ` [${i.id}]` : ""} ${i.message} → ${i.action}`)
		.join("\n");
}

// ── anchors / touched paths ─────────────────────────────────────────────────

export function isMemoryPath(rel: string): boolean {
	return rel === MEMORY_DIR || rel.startsWith(`${MEMORY_DIR}/`);
}

/** Entries whose anchors equal `rel` or contain it. Memory files never match. */
export function matchAnchors(entries: readonly Entry[], rel: string): Entry[] {
	if (isMemoryPath(rel)) return [];
	return entries.filter(e => e.anchors.some(a => rel === a || rel.startsWith(`${a}/`)));
}

const HASHLINE_HEADER = /^\[([^\]\r\n]+?)#[0-9A-Fa-f]{4}\]/gm;
const HASHLINE_MV = /^[ \t]*MV[ \t]+(?:"([^"\r\n]+)"|'([^'\r\n]+)'|(\S+))[ \t]*$/gm;
const WRAPPED_PATH = /^\[(.+?)#[0-9A-Fa-f]{4}\]$/;

function collectStrings(value: unknown, out: string[], depth = 0): void {
	if (typeof value === "string") out.push(value);
	else if (depth < 4 && Array.isArray(value)) for (const v of value) collectStrings(v, out, depth + 1);
	else if (depth < 4 && value !== null && typeof value === "object") {
		for (const v of Object.values(value)) collectStrings(v, out, depth + 1);
	}
}

/** Repo-relative POSIX path, or undefined when `p` lies outside `cwd`. */
export function toRepoPath(p: string, cwd: string): string | undefined {
	const bare = WRAPPED_PATH.exec(p.trim())?.[1] ?? p.trim();
	if (bare === "") return undefined;
	const rel = isAbsolute(bare) ? relative(cwd, bare) : normalize(bare);
	if (rel === "" || rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) return undefined;
	return rel.split(sep).join("/");
}

/** Paths an `edit`/`write` call touched: `path`, `paths`, hashline headers and `MV` targets. */
export function touchedPaths(input: unknown, cwd: string): string[] {
	const raw: string[] = [];
	if (input !== null && typeof input === "object") {
		const rec = input as Record<string, unknown>;
		if (typeof rec.path === "string") raw.push(rec.path);
		if (Array.isArray(rec.paths)) for (const p of rec.paths) if (typeof p === "string") raw.push(p);
	}
	const texts: string[] = [];
	collectStrings(input, texts);
	for (const text of texts) {
		for (const m of text.matchAll(HASHLINE_HEADER)) if (m[1]) raw.push(m[1]);
		for (const m of text.matchAll(HASHLINE_MV)) {
			const dest = m[1] ?? m[2] ?? m[3];
			if (dest) raw.push(dest);
		}
	}
	const out = new Set<string>();
	for (const p of raw) {
		const rel = toRepoPath(p, cwd);
		if (rel !== undefined) out.add(rel);
	}
	return [...out];
}

// ── prompt classification ───────────────────────────────────────────────────

// Only phrases that announce a standing instruction. Words like 默认/总是/不再 or
// always/never show up in ordinary technical prompts and would nag every turn.
const REMEMBER_ZH = /记住|记一下|以后|今后|往后|从现在起|一律|不要再|别再|永远别|千万别/;
const REMEMBER_EN =
	/\b(?:remember|from now on|going forward|from here on|don'?t ever|do not ever|stop (?:doing|using))\b/i;

/** True when the user text reads like a durable preference or correction. */
export function looksDurable(text: string): boolean {
	return REMEMBER_ZH.test(text) || REMEMBER_EN.test(text);
}
