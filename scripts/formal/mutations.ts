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

def unbindMissingKey (_ _ _ : Bool) : RustM Bool := .ok true

def reuseDeviceId {T : Type} (original : T) (_ : Bool) (_ : CoreModels.core.option.Option T) :
    RustM (CoreModels.core.option.Option T) := .ok (.Some original)

def acceptUnidentifiedGrant (addressMatch : CoreModels.core.option.Option Bool) (google : Bool) :
    RustM engine.authorize.GrantIdentityCheck :=
  match addressMatch with
  | .None => .ok .Verified
  | .Some _ => engine.authorize.grant_identity_check addressMatch google

def ignoreCardDavHost (scheme _ : Bool) (configured target : U16) : RustM Bool :=
  .ok (decide (scheme = true ∧ configured = target))

open fluxmail_engine.engine.outgoing

def resendConfirmedOutbox (phase : storage.OutboxPhase) (sending smtp : Bool) :
    RustM deliver.DeliveryAction :=
  match phase with
  | .Submitted => .ok (.Submit .None)
  | _ => deliver.delivery_action phase sending smtp

def resendAmbiguousOutbox (phase : storage.OutboxPhase) (sending smtp : Bool) :
    RustM deliver.DeliveryAction :=
  match phase with
  | .Submitting => .ok (.Submit .None)
  | _ => deliver.delivery_action phase sending smtp

def reopenAcceptedOutbox (phase : storage.OutboxPhase) (scheduled : CoreModels.core.option.Option I64)
    (sending failed : Bool) : RustM RetryPlan :=
  match phase with
  | .Appending _ => .ok (.Reset .Ready)
  | _ => retry_plan phase scheduled sending failed

def forgetScheduledOutbox (phase : storage.OutboxPhase) (scheduled : CoreModels.core.option.Option I64)
    (sending failed : Bool) : RustM RetryPlan :=
  match phase with
  | .Submitting => .ok (.Reset .Ready)
  | _ => retry_plan phase scheduled sending failed

def allowNextBackupFormat (found : U32) : RustM Bool :=
  .ok (decide (found.val ≤ 2))

def replaceHeldBackupIdentity (I : Type) (_added : Bool) (existing : CoreModels.core.option.Option I) :
    RustM (engine.backup.BackupIdentityAction I) :=
  match existing with
  | .None => .ok .Add
  | .Some id => .ok (.Update id)

def imapReuseDifferentEpoch (_ : CoreModels.core.option.Option U32) (_ : U32) : RustM Bool :=
  .ok true

def imapCommitIncomplete (_ : Bool) (previous reported fetched : CoreModels.core.option.Option U32) :
    RustM (CoreModels.core.option.Option (CoreModels.core.option.Option U32)) :=
  driver.imap.sync.recorded_uid_next true previous reported fetched

def imapTrustReported (complete : Bool) (_ reported _ : CoreModels.core.option.Option U32) :
    RustM (CoreModels.core.option.Option (CoreModels.core.option.Option U32)) :=
  .ok (if complete then .Some reported else .None)

def assumeVerified {U M E : Type} (click : Bool) (url : core.option.Option U)
    (mail : core.option.Option M) (_ : core.result.Result Bool E) :
    RustM (core.result.Result (engine.outgoing.WayOut U M) E) :=
  engine.outgoing.select_way_out click url mail (.Ok true)

def allowByDefault (_ _ : Bool) : RustM sanitize.Remote := .ok .Allow
def keepStripped (https : Bool) (_ : sanitize.Remote) : RustM Bool := .ok https

def ignoreDeadline (now due : I64) (limit : U32) (_ : I64) : RustM Bool :=
  .ok (decide (now.val < due.val ∧ due.val - now.val ≤ limit.val))

def offByOne (age : I64) : RustM U64 :=
  if age.val = 345600 then .ok 70#u64 else engine.contacts.recency_weight age
`;

const storage = `
open fluxmail_store_sqlite

def ignoreOwner (_ _ : I64) (redundant : Bool) : RustM Bool := .ok (!redundant)
def allowDowngrade (_ _ : I64) : RustM migrate.MigrationPlan := .ok .Open
`;

const protocol = `
open fluxmail_proto.attachment_security

def allowTransfer (k : AttachmentThreatKind) (l : AttachmentRiskLevel) : RustM (Bool × Bool × Bool) := do
  let (preview, _, strip) ← finding_policy k l
  .ok (preview, false, strip)

def forgetOld (_ incoming : Policy.Restrictions) : RustM Policy.Restrictions := .ok incoming
def ignoreIncoming (old _ : Policy.Restrictions) : RustM Policy.Restrictions := .ok old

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

const finding = "fluxmail_proto.attachment_security.finding_policy";
const merge = "fluxmail_proto.attachment_security.merge_restrictions";
const cases = [
  { spec: "Engine.Spec.restored_scope_spec", target: "fluxmail_engine.engine.backup.restored_scope",
    replacement: "reuseDeviceId", proof: `have e := (h Bool true .None).1
  simp [reuseDeviceId] at e` },
  { spec: "Engine.Spec.backup_key_spec", target: "fluxmail_engine.engine.backup.backup_key_allowed",
    replacement: "unbindMissingKey", proof: `have e := h true true false
  simp [unbindMissingKey] at e` },
  { spec: "Engine.Spec.grant_identity_spec", target: "fluxmail_engine.engine.authorize.grant_identity_check",
    replacement: "acceptUnidentifiedGrant", proof: `have e := h .None false
  simp [acceptUnidentifiedGrant] at e` },
  { spec: "Engine.Spec.credential_origin_spec", target: "fluxmail_engine.login.credential_origin_allowed",
    replacement: "ignoreCardDavHost", proof: `have e := h true false 443#u16 443#u16
  simp [ignoreCardDavHost] at e` },
  { spec: "Engine.Spec.outbox_delivery_spec", target: "fluxmail_engine.engine.outgoing.deliver.delivery_action",
    replacement: "resendConfirmedOutbox", proof: `have e := (h true true).1
  simp [resendConfirmedOutbox] at e` },
  { spec: "Engine.Spec.outbox_delivery_spec", target: "fluxmail_engine.engine.outgoing.deliver.delivery_action",
    replacement: "resendAmbiguousOutbox", proof: `have e := (h true true).2.1
  simp [resendAmbiguousOutbox] at e` },
  { spec: "Engine.Spec.outbox_retry_spec", target: "fluxmail_engine.engine.outgoing.retry_plan",
    replacement: "reopenAcceptedOutbox", proof: `have e := (h.2 true .None).1 .None
  simp [reopenAcceptedOutbox] at e` },
  { spec: "Engine.Spec.outbox_retry_spec", target: "fluxmail_engine.engine.outgoing.retry_plan",
    replacement: "forgetScheduledOutbox", proof: `have e := (h.2 true (.Some 60#i64)).2.1
  simp [forgetScheduledOutbox] at e` },
  { spec: "Engine.Spec.backup_format_spec", target: "fluxmail_engine.engine.backup.backup_format_supported",
    replacement: "allowNextBackupFormat", proof: `have e := h 2#u32
  simp [allowNextBackupFormat] at e` },
  { spec: "Engine.Spec.backup_identity_spec", target: "fluxmail_engine.engine.backup.backup_identity_action",
    replacement: "replaceHeldBackupIdentity", proof: `have e := h U32 false (.Some 5#u32)
  simp [replaceHeldBackupIdentity] at e` },
  { spec: "Engine.Spec.imap_epoch_spec", target: "fluxmail_engine.driver.imap.sync.same_uid_epoch",
    replacement: "imapReuseDifferentEpoch", proof: `have e := h (.Some 1#u32) 2#u32
  simp [imapReuseDifferentEpoch] at e` },
  { spec: "Engine.Spec.imap_uid_progress_spec", target: "fluxmail_engine.driver.imap.sync.recorded_uid_next",
    replacement: "imapCommitIncomplete", proof: `have e := (h false .None .None .None).1 rfl
  simp [imapCommitIncomplete, driver.imap.sync.recorded_uid_next] at e` },
  { spec: "Engine.Spec.imap_uid_progress_spec", target: "fluxmail_engine.driver.imap.sync.recorded_uid_next",
    replacement: "imapTrustReported", proof: `obtain ⟨next, e, rank⟩ := (h true (.Some 9#u32) (.Some 2#u32) (.Some 5#u32)).2 rfl
  simp [imapTrustReported, RustM.ok.injEq] at e
  subst next
  have different : ¬ (Engine.Spec.imap_uid_rank (.Some 2#u32) = max (Engine.Spec.imap_uid_rank (.Some 9#u32)) (max (Engine.Spec.imap_uid_rank (.Some 2#u32)) (Engine.Spec.imap_uid_rank (.Some 5#u32)))) := by decide
  exact different rank` },
  { spec: "Storage.Spec.isolation_spec", target: "fluxmail_store_sqlite.relocate.relocation_allowed",
    replacement: "ignoreOwner", proof: `have e := h 1#i64 2#i64 false
  simp [ignoreOwner] at e` },
  { spec: "Storage.Spec.migration_spec", target: "fluxmail_store_sqlite.migrate.migration_plan",
    replacement: "allowDowngrade", proof: `have e := (h 2#i64 1#i64).1.mpr (by decide)
  simp [allowDowngrade] at e` },
  { spec: "Engine.Spec.unsubscribe_spec", target: "fluxmail_engine.engine.outgoing.select_way_out",
    replacement: "assumeVerified", proof: `have e := @h Unit Unit Unit true (.Some ()) .None (.Err ())
  simp [assumeVerified, engine.outgoing.select_way_out, Policy.unsubscribe] at e` },
  { spec: "Engine.Spec.image_spec", target: "fluxmail_engine.sanitize.remote_mode",
    replacement: "allowByDefault", proof: `have e := h true false false
  simp [allowByDefault, sanitize.load_image, Policy.image] at e` },
  { spec: "Engine.Spec.strip_spec", target: "fluxmail_engine.sanitize.load_image",
    replacement: "keepStripped", proof: `have e := h true
  simp [keepStripped] at e` },
  { spec: "Engine.Spec.release_spec", target: "fluxmail_engine.submit.release_allowed",
    replacement: "ignoreDeadline", proof: `have e := h 0#i64 2#i64 2#u32 1#i64
  simp [ignoreDeadline] at e` },
  { spec: "Engine.Spec.recency_spec", target: "fluxmail_engine.engine.contacts.recency_weight",
    replacement: "offByOne", proof: `have e := h 345600#i64
  simp [offByOne] at e` },
  ...["finding_spec", "containment_spec"].map(name => ({
    spec: `Protocol.Spec.${name}`, target: finding, replacement: "allowTransfer",
    proof: `have e := h .ExternalReference .Blocked
  simp [allowTransfer, finding_policy] at e`,
  })),
  { spec: "Protocol.Spec.merge_spec", target: merge, replacement: "forgetOld",
    proof: `have e := h (false, false, true, false) (false, false, false, false)
  simp [forgetOld, Policy.restrict] at e` },
  { spec: "Protocol.Spec.accumulate_spec", target: merge, replacement: "ignoreIncoming",
    proof: `have e := h .ExternalReference (false, false, false, false)
  simp [ignoreIncoming, finding_policy] at e` },
];

export function mutations(mod: string, targets: string[], contracts: string[]) {
  const missingTargets = new Set(targets), missingSpecs = new Set(contracts);
  const definitions = ({ Engine: engine, Protocol: protocol, Storage: storage } as Record<string, string>)[mod];
  if (!definitions) throw Error(`${mod} 缺少变异定义`);
  const checks = [];
  for (const {spec, target, replacement, proof} of cases) {
    if (!spec.startsWith(`${mod}.Spec.`)) continue;
    if (!contracts.includes(spec) || !targets.includes(target)) throw Error(`变异引用未登记的规格或目标 ${spec} ${target}`);
    missingSpecs.delete(spec);
    missingTargets.delete(target);
    const name = `Mutant${checks.length}`;
    checks.push(`run_cmd mutate \`${spec} \`${target} \`${replacement} \`${name}
theorem reject${name} : ¬ ${name} := by
  intro h
  ${proof}
run_cmd auditTheorem \`reject${name}`);
  }
  if (missingSpecs.size || missingTargets.size) {
    throw Error(`缺少变异反例 ${[...missingSpecs, ...missingTargets].join(", ")}`);
  }
  return prelude + definitions + checks.join("\n");
}
