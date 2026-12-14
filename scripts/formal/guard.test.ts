import { expect, test } from "bun:test";
import { approved, compare, protectedPath } from "./guard";
import { sourceRanges, uncovered } from "./coverage";
import { checkFeatures, operations, protocolPath, requireTestResults } from "./features";
import { proofPlan } from "./plan";
import { mutations } from "./mutations";
import { auditExternals } from "./externals";
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

test("a simultaneous target and theorem removal cannot erase the obligation silently", () => {
  const config = (name: string) => `[scenario.engine]\ninclude=["engine::${name}"]`;
  const before = (p: string) => p === "hax.toml" ? config("file") : "";
  const review = compare(["hax.toml", "proofs/engine/Engine/Spec/Mail.lean"], before, () => config("new"));
  expect(review).toContain("撤销提取 engine::file");
  expect(review).toContain("proofs/engine/Engine/Spec/Mail.lean");
  expect(protectedPath("proofs/engine/Engine/Verification/Mail.lean")).toBeFalse();
  for (const p of ["proofs/engine/Engine/Invariants/Mail.lean", "proofs/Audit.lean", "scripts/formal/main.ts",
    "proofs/foundation/Foundation.lean", ".github/workflows/formal-baseline.yml", ".github/CODEOWNERS",
    "AGENTS.md", "scripts/formal/features.ts"]) expect(protectedPath(p)).toBeTrue();
});

test("a new verification date preserves a decision but reversal or removal requires review", () => {
  const path = ".omp/memory/entries/remote-images.md";
  const before = "---\nkind: decision\nverified: 2026-12-12\n---\nBlock by default";
  const diff = (after: string) => compare([path], () => before, () => after);
  expect(diff(before.replace("Block", "Load"))).toContain(path);
  expect(diff("")).toContain(path);
  expect(diff(before.replace("12-12", "12-14"))).toEqual([]);
});

test("approval binds to the revision and reviewer and can be revoked", () => {
  const review = {user: {login: "maintainer"}, author_association: "OWNER", state: "APPROVED",
    commit_id: "abc"};
  expect(approved([review], "abc", "dev")).toBeTrue();
  expect(approved([review], "def", "dev")).toBeFalse();
  expect(approved([review], "abc", "maintainer")).toBeFalse();
  for (const delta of [{state: "CHANGES_REQUESTED"}, {author_association: "NONE"}, {state: "DISMISSED"}]) {
    expect(approved([review, {...review, ...delta}], "abc", "dev")).toBeFalse();
  }
});

test("extraction does not cover changed callers, neighboring functions or deleted logic", () => {
  const text = "/-- [p::event::f]:\n    Source: 'src/event.rs', lines 9:0-12:1 -/";
  const ranges = sourceRanges(text, ["p.event.f"]);
  expect(() => sourceRanges(text, ["p.other.f"])).toThrow("缺少源码坐标");
  const patch = `diff --git a/src/event.rs b/src/event.rs
--- a/src/event.rs
+++ b/src/event.rs
@@ -9 +9 @@
-old
+new
@@ -12,0 +12,2 @@
+}
+fn bypass() {}
@@ -20 +21 @@
-f()
+true
@@ -26 +26,0 @@
-check();`;
  expect(uncovered(patch, ranges)).toEqual(["src/event.rs:13", "src/event.rs:21", "src/event.rs:26 删除逻辑"]);
});

test("new query, command and event variants need evidence even with nested payloads", () => {
  const before = readFileSync(protocolPath, "utf8");
  const after = before.replace("pub enum Query {", "pub enum Query {\n    NewQuery,")
    .replace("pub enum Command {", "pub enum Command {\n    NewCommand { x: Result<(A, B), C> },")
    .replace("pub enum Event {", "pub enum Event {\n    NewEvent(A, B),");
  expect(() => checkFeatures(before, after)).toThrow("Query.NewQuery, Command.NewCommand, Event.NewEvent");
  expect(() => checkFeatures(before, before.replace("    SendLater {", "    Renamed {"))).toThrow("Command.SendLater");
  expect(() => operations(before.replace("pub enum Event {", "pub enum Event {\n    invalid!(),"))).toThrow("变体");
});

test("an ignored, missing or similarly named test cannot discharge a runtime boundary", () => {
  const tests = new Set(["delivery::confirmed"]);
  for (const output of ["running 0 tests", "test delivery::confirmed ... ignored", "test delivery::confirmed_again ... ok"]) {
    expect(() => requireTestResults(output, tests)).toThrow("delivery::confirmed");
  }
});

test("a new target or an extra contract cannot inherit another mutation", () => {
  const specs = [...checkFeatures()].filter(spec => spec.startsWith("Engine.Spec."));
  const names = proofPlan().find(row => row.mod === "Engine")!.targets;
  expect(() => mutations("Engine", [...names, "engine.new"], specs)).toThrow("缺少变异反例 engine.new");
  expect(() => mutations("Engine", names, [...specs, "Engine.Spec.extra"])).toThrow("缺少变异反例 Engine.Spec.extra");
});

test("modifying both the generated template and the assumption cannot introduce a model", () => {
  const dir = mkdtempSync(join(tmpdir(), "fluxmail-model-"));
  try {
    for (const folder of ["Assumptions", "Extraction"]) mkdirSync(`${dir}/Storage/${folder}`, { recursive: true });
    const injected = "module\naxiom unchecked : False\n";
    writeFileSync(`${dir}/Storage/Extraction/FunsExternal_Template.lean`, injected);
    writeFileSync(`${dir}/Storage/Assumptions/FunsExternal.lean`, injected);
    writeFileSync(`${dir}/Storage/Extraction/FunsExternal.lean`, "module\n\npublic import Storage.Assumptions.FunsExternal");
    expect(() => auditExternals(dir, "Storage", "fluxmail_store_sqlite")).toThrow("未审核的外部模型");
    writeFileSync(`${dir}/Storage/Assumptions/Unknown.lean`, injected);
    expect(() => auditExternals(dir, "Storage", "fluxmail_store_sqlite")).toThrow("外部文件集合变化");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
