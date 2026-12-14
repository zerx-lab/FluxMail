import { expect, test } from "bun:test";
import { approved, compare, protectedPath } from "./guard";
import { sourceRanges, uncovered } from "./coverage";

test("a simultaneous target and theorem removal cannot erase the obligation silently", () => {
  const config = (name: string) => `[scenario.engine]\ninclude=["engine::${name}"]`;
  const before = (p: string) => p === "hax.toml" ? config("file") : "";
  const review = compare(["hax.toml", "proofs/engine/Engine/Spec/Mail.lean"], before, () => config("new"));
  expect(review).toContain("撤销提取 engine::file");
  expect(review).toContain("proofs/engine/Engine/Spec/Mail.lean");
  expect(protectedPath("proofs/engine/Engine/Verification/Mail.lean")).toBeFalse();
  for (const p of ["proofs/engine/Engine/Invariants/Mail.lean", "proofs/Audit.lean", "scripts/formal/main.ts",
    "proofs/foundation/Foundation.lean", ".github/workflows/formal-baseline.yml"]) expect(protectedPath(p)).toBeTrue();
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
