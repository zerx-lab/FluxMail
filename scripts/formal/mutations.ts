// 在内存中替换真实规格里的常量，要求 Lean 给出反例。语法错、超时都算失败。
const prelude = `
open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open RustM ControlFlow Error
noncomputable section

def mutate (spec target replacement result : Lean.Name) : CommandElabM Unit := do
  let .defnInfo contract ← getConstInfo spec | throwError "expected contract"
  let value := contract.value.replace fun e =>
    if e.isConstOf target then some (mkConst replacement) else none
  if value == contract.value then throwError "unused mutation {target}"
  liftCoreM <| addDecl (.defnDecl { contract with «name» := result, «value» := value, all := [result] })
`;

const engine = `
open fluxmail_engine

def ignoreDeadline (now due : I64) (limit : U32) (_ : I64) : RustM Bool :=
  .ok (decide (now.val < due.val ∧ due.val - now.val ≤ limit.val))
run_cmd mutate \`Engine.Spec.release_spec \`fluxmail_engine.submit.release_allowed \`ignoreDeadline \`LateRelease
example : ¬ LateRelease := by
  intro h
  have e := h 0#i64 2#i64 2#u32 1#i64
  simp [ignoreDeadline] at e

def offByOne (age : I64) : RustM U64 :=
  if age.val = 345600 then .ok 70#u64 else engine.contacts.recency_weight age
run_cmd mutate \`Engine.Spec.recency_spec \`fluxmail_engine.engine.contacts.recency_weight \`offByOne \`EarlyDrop
example : ¬ EarlyDrop := by
  intro h
  have e := h 345600#i64
  simp [offByOne] at e
`;

const protocol = `
open fluxmail_proto.attachment_security

def allowTransfer (k : AttachmentThreatKind) (l : AttachmentRiskLevel) : RustM (Bool × Bool × Bool) := do
  let (preview, _, strip) ← finding_policy k l
  .ok (preview, false, strip)
run_cmd mutate \`Protocol.Spec.containment_spec \`fluxmail_proto.attachment_security.finding_policy \`allowTransfer \`Leak
example : ¬ Leak := by
  intro h
  have e := h .ExternalReference .Blocked
  simp [allowTransfer, finding_policy] at e

theorem trivialProof (k l) : finding_policy k l = finding_policy k l := rfl
theorem restrictedProof (_ : False) : Protocol.Spec.finding_spec := Protocol.finding_spec
-- 此公理仅在隔离的负例中出现。即使命题类型完全正确，也必须拒绝这种证明。
axiom unsupported : Protocol.Spec.finding_spec
theorem assumedProof : Protocol.Spec.finding_spec := unsupported
run_cmd do
  for (candidate, reason) in [(\`trivialProof, "contract mismatch"), (\`restrictedProof, "contract mismatch"),
      (\`removedProof, "missing theorem"), (\`assumedProof, "unapproved axiom")] do
    let rejected ← try
      checkContract \`Protocol.Spec.finding_spec candidate
      pure false
    catch ex =>
      unless (← ex.toMessageData.toString).contains reason do throw ex
      pure true
    unless rejected do throwError "invalid theorem passed: {candidate}"
`;

export function mutations(mod: string) {
  if (mod === "Engine") return prelude + engine;
  if (mod === "Protocol") return prelude + protocol;
  throw Error(`${mod} 缺少变异用例`);
}
