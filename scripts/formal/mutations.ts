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

open fluxmail_engine

def acceptIntermediateSmtp {R E : Type}
    (observed : CoreModels.core.result.Result (U16 × R) E) (mode : submit.SmtpTransfer) :
    RustM (submit.SmtpFinalReply R E) :=
  match observed with
  | .Ok (code, _) =>
    if code.val = 354 then .ok .Accepted else submit.smtp_final_reply observed mode
  | .Err _ => submit.smtp_final_reply observed mode

def fallbackOnDataSmtp {R E : Type}
    (observed : CoreModels.core.result.Result (U16 × R) E) (mode : submit.SmtpTransfer) :
    RustM (submit.SmtpFinalReply R E) :=
  match observed with
  | .Ok (code, reply) =>
    if code.val = 554 then .ok (.UrlRefused reply) else submit.smtp_final_reply observed mode
  | .Err _ => submit.smtp_final_reply observed mode

def retryInterruptedSmtp {R E : Type}
    (observed : CoreModels.core.result.Result (U16 × R) E) (mode : submit.SmtpTransfer) :
    RustM (submit.SmtpFinalReply R E) :=
  match observed with
  | .Err failure => .ok (.Unconfirmed .Protocol (.Err failure))
  | .Ok _ => submit.smtp_final_reply observed mode

def retryUnconfirmedSmtp (_ : remote.RemoteErrorKind) : RustM Bool := .ok true

def acceptNegativeIdentity {A : Type} (_ : oauth.EmailVerification)
    (email username : core.option.Option A) : RustM (oauth.IdentityClaim A) :=
  oauth.select_identity_claim .Unspecified email username

def preferYandexDefault {A : Type} (owned defaultEmail listed : core.option.Option A) :
    RustM (core.option.Option A) := oauth.select_yandex_identity defaultEmail owned listed

def acceptDifferentOAuthGrant (exact : core.option.Option Bool) (google : Bool) :
    RustM engine.authorize.GrantIdentityCheck :=
  match exact with
  | .Some false => .ok .Verified
  | _ => engine.authorize.grant_identity_check exact google

open fluxmail_engine

def allowSheetImages (surface : sanitize.Surface) (target : sanitize.Target)
    (remote : sanitize.Remote) : RustM sanitize.ResourceAction :=
  match surface, target, remote with
  | .Stylesheet, .RemoteHttps, .Allow => .ok .Keep
  | _, _, _ => sanitize.resource_action surface target remote

def cssUseLastTarget (_ incoming : sanitize.Target) : RustM sanitize.Target :=
  .ok incoming

def codeBelowThreshold (intent inBody : Bool) (score runnerUp : U16) : RustM Bool :=
  .ok (decide (intent = true ∧ inBody = true ∧ 59 ≤ score.val ∧ runnerUp.val + 15 ≤ score.val))

def codeAllowTie (intent inBody : Bool) (score runnerUp : U16) : RustM Bool :=
  .ok (decide (intent = true ∧ inBody = true ∧ 60 ≤ score.val ∧ runnerUp.val ≤ score.val))

def snapshotTrustStatus (_ status selected : Engine.Spec.ModSeqReport) :
    RustM (CoreModels.core.option.Option Engine.Spec.ModSeqReport) :=
  match selected with
  | .None => .ok (.Some status)
  | .Some _ => .ok (.Some selected)

def snapshotTrustSelection (_ _ selected : Engine.Spec.ModSeqReport) :
    RustM (CoreModels.core.option.Option Engine.Spec.ModSeqReport) := .ok (.Some selected)

def snapshotAnyArrival (before selected fetched : U32) : RustM Bool :=
  .ok (decide (selected.val ≤ before.val ∨ fetched.val > 0))

def snapshotIgnoreUnseen (knownExists _ reportedExists reportedUnseen : U32) : RustM Bool :=
  .ok (decide (knownExists = reportedExists ∧ reportedUnseen.val ≤ reportedExists.val))

def prematureCancel (_ : storage.OutboxPhase) (_ : Bool) : RustM engine.outgoing.Cancellation := .ok .Undo
def stalePoll (_ : store_remote.SubmissionStatus) (claimed : Bool)
    (_ : core.option.Option Bool) : RustM Bool := .ok claimed
def forgetCompensation {T K E : Type} (_ : core.option.Option T)
    (_ : core.result.Result (core.option.Option K) E) (_ : E) : RustM (engine.keys.KeyWrite T E) := .ok .Commit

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

def ignoreMailOnly {U : Type} (url : core.option.Option U) (_ allowed : Bool) :
    RustM (core.option.Option U) :=
  .ok (if allowed then url else .None)

def allowByDefault (_ _ : Bool) : RustM sanitize.Remote := .ok .Allow
def keepStripped (https : Bool) (_ : sanitize.Remote) : RustM Bool := .ok https

def ignoreDeadline (now due : I64) (limit : U32) (_ : I64) : RustM Bool :=
  .ok (decide (now.val < due.val ∧ due.val - now.val ≤ limit.val))

def offByOne (age : I64) : RustM U64 :=
  if age.val = 345600 then .ok 70#u64 else engine.contacts.recency_weight age
`;

const storage = `
open fluxmail_store_sqlite

def commitOnFailure {E : Type} (_ : migrate.MigrationStep) (_ : Bool)
    (_ : core.result.Result Unit E) : RustM (core.result.Result migrate.MigrationStep E) := .ok (.Ok .Commit)

def ignoreOwner (_ _ : I64) (redundant : Bool) : RustM Bool := .ok (!redundant)
def allowDowngrade (_ _ : I64) : RustM migrate.MigrationPlan := .ok .Open
`;

const protocol = `
open fluxmail_proto.attachment_security

def forceNetwork (_ _ : Bool) := fluxmail_proto.mail.reader_image_sources true false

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
  { spec: "Engine.Spec.smtp_final_reply_spec", target: "fluxmail_engine.submit.smtp_final_reply",
    replacement: "acceptIntermediateSmtp", proof: `have e := h (E := Unit) (.Ok (354#u16, ())) .Data
  change RustM.ok (submit.SmtpFinalReply.Accepted : submit.SmtpFinalReply Unit Unit) = .ok (.Unconfirmed .Unreachable (.Ok ())) at e
  simp at e` },
  { spec: "Engine.Spec.smtp_final_reply_spec", target: "fluxmail_engine.submit.smtp_final_reply",
    replacement: "fallbackOnDataSmtp", proof: `have e := h (E := Unit) (.Ok (554#u16, ())) .Data
  change RustM.ok (submit.SmtpFinalReply.UrlRefused () : submit.SmtpFinalReply Unit Unit) = .ok (.Refused ()) at e
  simp at e` },
  { spec: "Engine.Spec.smtp_retry_spec", target: "fluxmail_engine.submit.smtp_final_reply",
    replacement: "retryInterruptedSmtp", proof: `have e := h.2.2 (R := Unit) (.Err ()) .Bdat
  simp [retryInterruptedSmtp, submit.smtp_retry_safe] at e` },
  { spec: "Engine.Spec.smtp_retry_spec", target: "fluxmail_engine.submit.smtp_retry_safe",
    replacement: "retryUnconfirmedSmtp", proof: `have e := h.2.2 (R := Unit) (.Err ()) .Burl
  simp [retryUnconfirmedSmtp, submit.smtp_final_reply] at e` },
  { spec: "Engine.Spec.identity_claim_spec", target: "fluxmail_engine.oauth.select_identity_claim",
    replacement: "acceptNegativeIdentity", proof: `have e := @h Unit .Unverified (.Some ()) .None
  simp [acceptNegativeIdentity, oauth.select_identity_claim] at e` },
  { spec: "Engine.Spec.yandex_identity_spec", target: "fluxmail_engine.oauth.select_yandex_identity",
    replacement: "preferYandexDefault", proof: `have e := @h Bool (.Some true) (.Some false) .None
  simp [preferYandexDefault, oauth.select_yandex_identity] at e` },
  { spec: "Engine.Spec.identity_grant_composition_spec", target: "fluxmail_engine.engine.authorize.grant_identity_check",
    replacement: "acceptDifferentOAuthGrant", proof: `have e := @h Unit .Verified (.Some false) (.Some true) (.Ok (.Some true)) false
  simp [oauth.select_identity_claim, acceptDifferentOAuthGrant] at e` },
  { spec: "Engine.Spec.identity_grant_composition_spec", target: "fluxmail_engine.oauth.select_identity_claim",
    replacement: "acceptNegativeIdentity", proof: `have e := @h Unit .Malformed (.Some true) (.Some true) (.Ok (.Some true)) false
  simp [acceptNegativeIdentity, oauth.select_identity_claim, engine.authorize.grant_identity_check] at e` },
  { spec: "Engine.Spec.resource_action_spec", target: "fluxmail_engine.sanitize.resource_action",
    replacement: "allowSheetImages", proof: `have e := h .Stylesheet .RemoteHttps .Allow
  simp [allowSheetImages, Engine.Spec.expectedResourceAction] at e` },
  { spec: "Engine.Spec.css_resource_sequence_spec", target: "fluxmail_engine.sanitize.merge_css_targets",
    replacement: "cssUseLastTarget", proof: `have e := h false .Allow .Inline [.RemoteInsecure, .Inline]
  simp [cssUseLastTarget, List.foldlM_cons, List.foldlM_nil, pure_tc_eq, sanitize.resource_action, sanitize.load_image, Engine.Spec.retainsResource, Engine.Spec.allowsCssTarget] at e` },
  { spec: "Engine.Spec.accept_code_spec", target: "fluxmail_engine.verification.accept_code",
    replacement: "codeBelowThreshold", proof: `have e := h true true 59#u16 44#u16
  change RustM.ok true = .ok false at e
  simp [RustM.ok.injEq] at e` },
  { spec: "Engine.Spec.accept_code_spec", target: "fluxmail_engine.verification.accept_code",
    replacement: "codeAllowTie", proof: `have e := h true true 60#u16 60#u16
  change RustM.ok true = .ok false at e
  simp [RustM.ok.injEq] at e` },
  { spec: "Engine.Spec.imap_snapshot_mod_seq_spec", target: "fluxmail_engine.driver.imap.sync.snapshot_mod_seq",
    replacement: "snapshotTrustStatus", proof: `have e := (h.1 (.Some 1#u64) (.Some 2#u64) .None).2 (by simp [Engine.Spec.snapshot_mod_seq_admissible])
  simp [snapshotTrustStatus, RustM.ok.injEq] at e` },
  { spec: "Engine.Spec.imap_snapshot_mod_seq_spec", target: "fluxmail_engine.driver.imap.sync.snapshot_mod_seq",
    replacement: "snapshotTrustSelection", proof: `have e := (h.1 (.Some 3#u64) (.Some 1#u64) (.Some 2#u64)).2 (by simp [Engine.Spec.snapshot_mod_seq_admissible, Engine.Spec.snapshot_mod_seq_rank])
  simp [snapshotTrustSelection, RustM.ok.injEq] at e` },
  { spec: "Engine.Spec.imap_arrival_coverage_spec", target: "fluxmail_engine.driver.imap.sync.arrivals_cover_growth",
    replacement: "snapshotAnyArrival", proof: `have e := h 1#u32 3#u32 1#u32
  simp [snapshotAnyArrival, RustM.ok.injEq] at e` },
  { spec: "Engine.Spec.imap_snapshot_counts_spec", target: "fluxmail_engine.driver.imap.sync.reported_counts_match",
    replacement: "snapshotIgnoreUnseen", proof: `have e := h 2#u32 0#u32 2#u32 1#u32
  simp [snapshotIgnoreUnseen, RustM.ok.injEq] at e` },
  { spec: "Protocol.Spec.reader_sources_spec", target: "fluxmail_proto.mail.reader_image_sources",
    replacement: "forceNetwork", proof: `have e := h false false
  simp [forceNetwork, fluxmail_proto.mail.reader_image_sources, Policy.image] at e
  have lengths := congrArg (fun s : Str => s.leng) e
  simp only [toStr, Slice.from, List.length_map, ByteArray.length_toList] at lengths
  exact absurd lengths (by decide)` },
  { spec: "Engine.Spec.cancel_spec", target: "fluxmail_engine.engine.outgoing.cancellation",
    replacement: "prematureCancel", proof: `have e := h .Submitting true
  simp [prematureCancel] at e` },
  { spec: "Engine.Spec.poll_spec", target: "fluxmail_engine.engine.outgoing.deliver.cancel_after_poll",
    replacement: "stalePoll", proof: `have e := h .Pending false (.Some true)
  simp [stalePoll] at e` },
  { spec: "Engine.Spec.key_write_spec", target: "fluxmail_engine.engine.keys.key_write",
    replacement: "forgetCompensation", proof: `have e := h Bool Unit Bool (.Some true) (.Err true) false
  simp [forgetCompensation] at e` },
  { spec: "Storage.Spec.transaction_spec", target: "fluxmail_store_sqlite.migrate.after_step",
    replacement: "commitOnFailure", proof: `have e := h Bool .Schema true (.Err false)
  simp [commitOnFailure] at e` },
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
  { spec: "Engine.Spec.eligible_list_url_spec", target: "fluxmail_engine.engine.outgoing.eligible_list_url",
    replacement: "ignoreMailOnly", proof: `have e := @h Unit (.Some ()) true true
  simp [ignoreMailOnly] at e` },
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
