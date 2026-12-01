// FluxMail project memory: keeps `.omp/memory/` honest and nudges the agent to
// record durable knowledge. Protocol: `.omp/RULES.md`. Logic: `./memory.ts`.
//
// Every handler is wrapped so a bug here can never break the session.
import type { ExtensionAPI } from "@oh-my-pi/pi-coding-agent";
import {
	type Issue,
	formatIssues,
	healthIssues,
	isMemoryPath,
	isoDate,
	loadMemory,
	looksDurable,
	matchAnchors,
	touchedPaths,
} from "./memory.ts";

const MESSAGE_TYPE = "fluxmail.memory";
const WRITE_TOOLS: readonly string[] = ["edit", "write"];
/** Failures of these tools are routine retries, not lessons. */
const NOISY_TOOLS: readonly string[] = ["read", "find", "grep", "glob", "search", "web_search", "wait", "edit", "write"];

type Rec = Record<string, unknown>;
type Handler = (event: Rec, ctx: Rec) => unknown;

interface ExecResult {
	stdout: string;
	code: number;
}

/** The slice of the host API this extension touches, typed loosely on purpose. */
interface LoosePi {
	on(event: string, handler: Handler): void;
	registerCommand(name: string, spec: { description: string; handler: (args: string, ctx: Rec) => unknown }): void;
	sendMessage(message: Rec, options?: Rec): unknown;
	exec(command: string, args: string[], options?: Rec): Promise<ExecResult>;
	logger?: { warn?: (...a: unknown[]) => void; debug?: (...a: unknown[]) => void };
}

interface Run {
	promptMatched: boolean;
	failed: Set<string>;
	resolved: boolean;
	memoryTouched: boolean;
	notified: Set<string>;
}

const newRun = (promptMatched = false): Run => ({
	promptMatched,
	failed: new Set(),
	resolved: false,
	memoryTouched: false,
	notified: new Set(),
});

const isSub = (ctx: Rec): boolean => (ctx.agent as Rec | undefined)?.kind === "sub";
const cwdOf = (ctx: Rec): string => (typeof ctx.cwd === "string" ? ctx.cwd : process.cwd());

export default function fluxmailMemory(api: ExtensionAPI): void {
	const pi = api as unknown as LoosePi;
	// Factories are re-run per session and per subagent, so this state is per agent.
	let run = newRun();
	let healthChecked = false;
	let healthText: { prompt: string; text: string } | undefined;
	let continued = false;

	const warn = (what: string, err: unknown): void => {
		try {
			pi.logger?.warn?.(`fluxmail-memory: ${what}`, err);
		} catch {
			// Logging must never be the thing that fails.
		}
	};

	const guard =
		(name: string, fn: Handler): Handler =>
		async (event, ctx) => {
			try {
				return await fn(event, ctx);
			} catch (err) {
				warn(name, err);
				return undefined;
			}
		};

	const on = (event: string, fn: Handler): void => pi.on(event, guard(event, fn));

	const gitDate =
		(root: string) =>
		async (anchor: string): Promise<string | undefined> => {
			try {
				const res = await pi.exec(
					"git",
					["log", "-1", "--format=%cs", "--", anchor, ":(exclude).omp/memory"],
					{ cwd: root },
				);
				const out = typeof res?.stdout === "string" ? res.stdout.trim() : "";
				return res?.code === 0 && /^\d{4}-\d{2}-\d{2}$/.test(out) ? out : undefined;
			} catch (err) {
				warn(`git log ${anchor}`, err);
				return undefined;
			}
		};

	const fullHealth = (root: string): Promise<Issue[]> =>
		healthIssues({ root, today: isoDate(new Date()), lastCommitDate: gitDate(root) });

	const resetSession = (): void => {
		run = newRun();
		healthChecked = false;
		healthText = undefined;
		continued = false;
	};

	on("session_switch", resetSession);
	on("session_clear", resetSession);

	on("agent_start", () => {
		run = newRun(run.promptMatched);
	});

	// ── 2. session-level health check + durable-preference reminder ─────────
	on("before_agent_start", async (event, ctx) => {
		if (isSub(ctx)) return undefined;
		if (event.reason !== undefined && event.reason !== "prompt") return undefined;
		const prompt = typeof event.prompt === "string" ? event.prompt : "";
		continued = false;

		const parts: string[] = [];
		let display = false;

		// The host may re-run this chain for one submission; deliver the same
		// health text again instead of losing it to the "once" flag.
		if (healthText && healthText.prompt === prompt) {
			parts.push(healthText.text);
			display = true;
		} else if (!healthChecked) {
			healthChecked = true;
			const issues = await fullHealth(cwdOf(ctx));
			if (issues.length > 0) {
				const text =
					`项目记忆健康检查发现 ${issues.length} 个问题(协议见 .omp/RULES.md)。` +
					`请在本次会话内处理,每条按其动作执行;条目与索引行同一次编辑内同步:\n${formatIssues(issues)}`;
				healthText = { prompt, text };
				parts.push(text);
				display = true;
			}
		} else {
			healthText = undefined;
		}

		if (looksDurable(prompt)) {
			run.promptMatched = true;
			parts.push(
				"这条用户消息像是长期偏好/纠正。若确属长期有效:本回合内按 .omp/RULES.md 记录或更新记忆" +
					"(条目 + 索引同一次编辑);若只是一次性要求,忽略此提醒。",
			);
		}

		if (parts.length === 0) return undefined;
		return { message: { customType: MESSAGE_TYPE, content: parts.join("\n\n"), display, attribution: "agent" } };
	});

	// ── 3. anchors touched by edit/write; structural check on memory edits ──
	on("tool_result", async (event, ctx) => {
		const tool = typeof event.toolName === "string" ? event.toolName : "";
		if (tool === "") return undefined;

		if (event.isError === true) {
			if (!NOISY_TOOLS.includes(tool)) run.failed.add(tool);
			return undefined;
		}
		if (run.failed.delete(tool)) run.resolved = true;
		if (!WRITE_TOOLS.includes(tool)) return undefined;

		const root = cwdOf(ctx);
		const paths = touchedPaths(event.input, root);
		if (paths.length === 0) return undefined;

		const notes: string[] = [];
		if (paths.some(isMemoryPath)) {
			run.memoryTouched = true;
			const issues = loadMemory(root).issues;
			if (issues.length > 0) {
				notes.push(`你刚改动了 .omp/memory/,结构检查发现问题,请立即修正:\n${formatIssues(issues)}`);
			}
		}

		const { entries } = loadMemory(root);
		for (const path of paths) {
			for (const entry of matchAnchors(entries, path)) {
				if (run.notified.has(entry.stem)) continue;
				run.notified.add(entry.stem);
				notes.push(
					`你刚改动了 \`${path}\`,它是记忆 \`${entry.stem}\`(${entry.summary ?? "无摘要"})的锚点。` +
						"若改动使该记忆的结论变化:现在更新条目与索引行并把 verified 改为今天;" +
						"若记忆已失效:现在删除条目与索引行;若仍成立:只把 verified 改为今天。",
				);
			}
		}
		return notes.length > 0 ? { additionalContext: notes.join("\n\n") } : undefined;
	});

	// ── 4. one-shot continuation to capture the lesson ──────────────────────
	on("session_stop", (event, ctx) => {
		if (isSub(ctx)) return undefined;
		const finished = run;
		run = newRun();
		if (event.stop_hook_active === true || continued) return undefined;
		if (finished.memoryTouched) return undefined;

		const reasons: string[] = [];
		if (finished.promptMatched) reasons.push("用户提出了长期偏好或纠正");
		if (finished.resolved) reasons.push("有工具调用先失败后成功");
		if (reasons.length === 0) return undefined;

		continued = true;
		return {
			continue: true,
			additionalContext:
				`收尾前检查记忆:本轮${reasons.join(",")}。` +
				"若有值得长期保留的内容(偏好、带理由的决策、失败后才发现的坑、代码里读不出的外部事实)," +
				"现在按 .omp/RULES.md 写入记忆(条目 + 索引同一次编辑);" +
				"否则只用一行说明「本轮无可沉淀的记忆」。不要为此做其他工作。",
		};
	});

	// ── 5. /memory-health ───────────────────────────────────────────────────
	pi.registerCommand("memory-health", {
		description: "Check .omp/memory for stale, broken or unindexed entries",
		handler: async (_args, ctx) => {
			try {
				const ui = ctx.ui as { notify?: (text: string, level?: string) => void } | undefined;
				const issues = await fullHealth(cwdOf(ctx));
				if (issues.length === 0) {
					ui?.notify?.("项目记忆健康:无问题", "info");
					return;
				}
				const text = `项目记忆健康检查:${issues.length} 个问题\n${formatIssues(issues)}`;
				ui?.notify?.(`项目记忆有 ${issues.length} 个问题,详见下方报告`, "warning");
				pi.sendMessage(
					{ customType: MESSAGE_TYPE, content: text, display: true, attribution: "agent" },
					{ triggerTurn: false },
				);
			} catch (err) {
				warn("memory-health", err);
			}
		},
	});
}
