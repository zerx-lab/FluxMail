import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { Glob, TOML } from "bun";

const root = resolve(import.meta.dir, "../..");
const files = (pattern: string) => [...new Glob(pattern).scanSync({ cwd: root })];
const projects = () => files("proofs/*/lakefile.toml").map(path => path.split("/")[1]);

function check(ok: unknown, message: string): asserts ok {
  if (!ok) throw Error(message);
}

function same(label: string, expected: string[], actual: string[]) {
  const want = new Set(expected), found = new Set(actual);
  check(want.size === expected.length && found.size === actual.length, `${label} 有重复项`);
  const missing = expected.filter(key => !found.has(key));
  const stale = actual.filter(key => !want.has(key));
  check(!missing.length && !stale.length, `${label} 缺少 [${missing}]，多余 [${stale}]`);
}

export type Scenario = { name: string; dir: string; mod: string; targets: string[]; specs: string[] };
export function proofPlan(): Scenario[] {
  const load = (path: string) => readFileSync(resolve(root, path), "utf8");
  const config = TOML.parse(load("hax.toml")) as {
    scenario: Record<string, { backend: string; package: string; include: string[]; "output-dir": string }>;
    versions: { lean: string };
  };
  const names = Object.keys(config.scenario);
  const packages = ["Cargo.toml", ...files("crates/*/Cargo.toml")];
  check(names.length, "hax.toml 缺少验证场景");
  same("hax 场景与证明目录", ["foundation", ...names], projects());
  check(load("proofs/foundation/lean-toolchain").trim() === config.versions.lean, "Foundation 工具链不一致");
  const rows = [];
  const registered = new Set<string>();
  for (const [name, scenario] of Object.entries(config.scenario)) {
    check(/^[a-z][a-z0-9-]*$/.test(name) && scenario.backend === "lean", `${name} 不是 Lean 场景`);
    const dir = `proofs/${name}`;
    const pkg = packages.find(path => {
      const meta = TOML.parse(load(path)).package;
      return meta && typeof meta === "object" && "name" in meta && meta.name === scenario.package;
    });
    check(pkg && resolve(root, pkg, "..", scenario["output-dir"]) === resolve(root, dir),
      `${name} 提取目录必须指向 ${dir}，不能使用旧提取物`);
    const mod = TOML.parse(load(`${dir}/lakefile.toml`)).name;
    check(typeof mod === "string" && /^[A-Z][A-Za-z0-9]*$/.test(mod), `${dir} 模块名无效`);
    check(load(`${dir}/lean-toolchain`).trim() === config.versions.lean, `${dir} Lean 版本与 hax.toml 不一致`);
    check(Array.isArray(scenario.include) && scenario.include.length, `${name} 缺少显式提取目标`);
    check(new Set(scenario.include).size === scenario.include.length, `${name} 重复提取目标`);
    const targets = scenario.include.map(target => {
      check(typeof target === "string" && /^[a-zA-Z_]\w*(?:::[a-zA-Z_]\w*)+$/.test(target)
        && target.split("::")[0] === scenario.package.replaceAll("-", "_"), `${name} 需要包内完整函数路径：${target}`);
      check(!registered.has(target), `跨场景重复提取 ${target}`);
      registered.add(target);
      return target.replaceAll("::", ".");
    });
    check(files(`${dir}/${mod}/Verification/**/*.lean`).length, `${name} 缺少证明文件`);
    const specs = files(`${dir}/${mod}/Spec/**/*.lean`).sort().map(path => {
      const module = path.slice(dir.length + 1, -5).replaceAll("/", ".");
      check(/^[A-Za-z][A-Za-z0-9.]*$/.test(module), `非法规格模块 ${path}`);
      return module;
    });
    check(specs.length, `${name} 缺少独立规格`);
    rows.push({ name, dir, mod, targets, specs });
  }
  return rows;
}

export function scenarioAlignment(plan: Scenario[]) {
  const names = ["foundation", ...plan.map(s => s.name)];
  const dirs = projects();
  const ids = new Map([...new Set([...names, ...dirs])].map((name, i) => [name, i]));
  const [expected, actual] = [names, dirs].map(keys => JSON.stringify(keys.map(k => ids.get(k))));
  return `theorem scenarios : Aligned ${expected} ${actual} := by
    apply aligned_of_check
    decide`;
}
