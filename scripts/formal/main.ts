import { readFileSync, rmSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { proofPlan, scenarioAlignment, type Scenario } from "./plan";
import { mutations } from "./mutations";
import { coverage, developmentCoverage, sourceRanges } from "./coverage";
import { auditExternals } from "./externals";
import { checkFeatures, protocolPath, verifyBoundaries } from "./features";
import { git } from "./guard";

const foundation = "proofs/foundation";
const haxVersion = "0.5.0";
const read = (file: string) => readFileSync(file, "utf8");
const audit = read("proofs/Audit.lean");
function run(cmd: string[], cwd = ".", input?: string) {
  execFileSync(cmd[0], cmd.slice(1), { cwd, input, stdio: [input === undefined ? "ignore" : "pipe", "inherit", "inherit"] });
}
function lean(dir: string, contents: string[], lake = false) {
  run([...(lake ? ["lake", "env"] : []), "lean", "-DwarningAsError=true", "--stdin"], dir, contents.join("\n") + "\n");
}
function verifyMemory(plan: Scenario[]) {
  const checks = ["revise_spec", "memoryAligned", "scenarios", "Policy.post_gate", "Policy.dns_failure",
    "Policy.image_gate", "Policy.one_view", "Policy.retains"];
  lean(foundation, [read("proofs/Memory.lean"), scenarioAlignment(plan), read("proofs/Policy.lean"), audit,
    ...checks.map(name => `run_cmd auditTheorem \`${name}`)]);
}
function verify({ name, dir, mod, targets, specs }: Scenario, requested: string, contracts: string[]) {
  rmSync(`${dir}/${mod}/Extraction/Funs.lean`, { force: true });
  run(["cargo", "hax", "extract", "--locked", name]);
  auditExternals(dir, mod, targets[0].split(".")[0]);
  sourceRanges(read(`${dir}/${mod}/Extraction/Funs.lean`), targets);
  run(["lake", "build", mod, ...specs], dir);
  const chains: Record<string, string[]> = {
    Engine: ["pending_delivery_chain", "failed_key_write", "smtp_lost_handoff_exactly_once_impossible"],
    Storage: ["recovery_cut", "version_tracks_schema"],
  };
  lean(dir, ["import Lean", `import ${mod}`, ...specs.map(s => `import ${s}`), audit,
    `run_cmd auditScenario \`${mod} "${targets.join(" ")}" "${contracts.join(" ")}" "${requested}"`,
    ...(chains[mod] ?? []).map(name => `run_cmd auditTheorem \`${mod}.${name}`),
    mutations(mod, targets, contracts)], true);
  console.log(`${name}: 契约验收与变异检查通过`);
}

const [mode, ...args] = process.argv.slice(2);
if ((mode === "rust" && ![0, 1, 3].includes(args.length))
    || (["coverage", "dev"].includes(mode) && args.length !== 1)
    || (!["rust", "coverage", "dev"].includes(mode) && args.length)) throw Error("参数不合法，运行 task --list");
switch (mode) {
  case "setup":
    if (!Bun.which("cargo-hax")) run(["cargo", "install", "--locked", "cargo-hax", "--version", `=${haxVersion}`]);
    run(["lake", "exe", "cache", "get"], foundation);
    break;
  case "core": case "math":
    lean(foundation, ["import Lean", readFileSync(0, "utf8"), audit, "run_cmd auditTheorem `answer"], mode === "math");
    break;
  case "memory": verifyMemory(proofPlan()); break;
  case "dev": developmentCoverage(args[0]); break;
  case "rust": case "all": case "mutate": case "coverage": {
    const scenarios = proofPlan();
    if (mode === "all") verifyMemory(scenarios);
    const contracts = [...checkFeatures(git("show", `HEAD:${protocolPath}`))];
    for (const spec of contracts) {
      if (!scenarios.some(row => spec.startsWith(`${row.mod}.Spec.`))) throw Error(`未登记的规格场景 ${spec}`);
    }
    const version = execFileSync("cargo", ["hax", "--version"], { encoding: "utf8" });
    if (!version.split(/\r?\n/).includes(`version=${haxVersion}`)) throw Error(`需要 cargo-hax ${haxVersion}，当前 ${version}`);
    const [name, mod, requested = ""] = mode === "rust" ? args : [];
    const plan = scenarios.filter(p => (!name || name === p.name) && (!mod || mod === p.mod));
    if (!plan.length || (args.length === 3 && !/^[A-Za-z_]\w*(?:\.\w+)*$/.test(requested))) throw Error("未知场景或定理");
    const failures = [];
    for (const row of plan) {
      try { verify(row, requested, contracts.filter(spec => spec.startsWith(`${row.mod}.Spec.`))); }
      catch (error) { console.error(error); failures.push(row.name); }
    }
    if (failures.length) throw Error(`验证失败: ${failures.join(", ")}`);
    if (mode === "all" || mode === "coverage") verifyBoundaries();
    if (mode === "coverage") coverage(plan, args[0]);
    const base = process.env.FORMAL_BASE;
    if (mode === "all" && base && !/^0+$/.test(base)) coverage(plan, base);
    break;
  }
  default: throw Error("未知任务，运行 task --list");
}
