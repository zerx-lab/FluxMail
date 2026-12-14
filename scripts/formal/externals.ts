import { readFileSync, readdirSync } from "node:fs";

// Audited empty Aeneas template. Only the header comments and line endings may vary.
const read = (path: string) => readFileSync(path, "utf8").replaceAll("\r\n", "\n").replace(/^(?:--[^\n]*\n)*/, "");
const settings = `@[expose] public section
open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
open Std.Do
set_option linter.dupNamespace false
set_option linter.hashCommand false
set_option linter.unusedVariables false
set_option linter.style.whitespace false
set_option linter.style.setOption false
set_option linter.style.longLine false
set_option linter.internalConstructors false

/- You can set the \`maxHeartbeats\` value with the \`-max-heartbeats\` CLI option -/
set_option maxHeartbeats 1000000

/- You can set the \`maxRecDepth\` value with the \`-max-recdepth\` CLI option -/
set_option maxRecDepth 2048`;

export function auditExternals(dir: string, mod: string, pkg: string) {
  const root = `${dir}/${mod}`;
  const kinds = mod === "Protocol" || mod === "Engine" ? ["FunsExternal", "TypesExternal"] : ["FunsExternal"];
  const expected = kinds.map(kind => `${kind}.lean`);
  const actual = readdirSync(`${root}/Assumptions`).sort();
  const generated = readdirSync(`${root}/Extraction`).filter(name => name.includes("External")).sort();
  const files = [...expected, ...kinds.map(kind => `${kind}_Template.lean`)].sort();
  if (actual.join() !== expected.join() || generated.join() !== files.join()) {
    throw Error(`${mod}: 外部文件集合变化 ${JSON.stringify({ actual, generated })}`);
  }
  for (const kind of kinds) {
    const functions = kind === "FunsExternal";
    const template = `module\npublic import Aeneas\npublic import CoreModels\n`
      + (functions ? `public import ${mod}.Extraction.Types\n` : "") + settings
      + (functions ? `\nopen ${pkg}` : "");
    const model = mod === "Engine" && !functions ? `

-- fluxmail-proto/src/lib.rs id! wraps an i64. Dispatch only carries this ID.
structure fluxmail_proto.mail.MailboxId where
  value : Aeneas.Std.I64` : "";
    if (read(`${root}/Extraction/${kind}_Template.lean`).trimEnd() !== template ||
        read(`${root}/Assumptions/${kind}.lean`).trimEnd() !== template + model) {
      throw Error(`${mod}: 未审核的外部模型 ${kind}`);
    }
    if (read(`${root}/Extraction/${kind}.lean`).trimEnd() !== `module\n\npublic import ${mod}.Assumptions.${kind}`) {
      throw Error(`${mod}: 外部导入变化 ${kind}`);
    }
  }
}
