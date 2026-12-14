import Engine.Extraction

open Aeneas Aeneas.Std fluxmail_engine
namespace Engine.Spec

abbrev ModSeqReport := CoreModels.core.option.Option U64

abbrev SnapshotModSeqPolicy :=
  ModSeqReport → ModSeqReport → ModSeqReport → RustM (CoreModels.core.option.Option ModSeqReport)

def snapshot_mod_seq_rank : ModSeqReport → Nat
  | .None => 0
  | .Some seq => seq.val + 1

-- The two observations are already filtered to the selected UID epoch.
-- SELECT supplies the candidate. STATUS and the old checkpoint are lower
-- bounds. If both responses omit the field, the engine can return to full
-- reconciliation without a mod-sequence.
def snapshot_mod_seq_admissible (previous status selected : ModSeqReport) : Prop :=
  match selected with
  | .None => status = .None
  | .Some _ => snapshot_mod_seq_rank previous ≤ snapshot_mod_seq_rank selected ∧
      snapshot_mod_seq_rank status ≤ snapshot_mod_seq_rank selected

-- Model the mod-sequence projection of the checkpoint. Deferral preserves
-- its last value. Other guards on the runtime commit may also defer a write.
def apply_snapshot_mod_seq (policy : SnapshotModSeqPolicy) (previous : ModSeqReport)
    (report : ModSeqReport × ModSeqReport) : RustM ModSeqReport := do
  let result ← policy previous report.1 report.2
  .ok (match result with | .Some selected => selected | .None => previous)

def imap_snapshot_mod_seq_spec : Prop :=
  (∀ previous status selected,
    (snapshot_mod_seq_admissible previous status selected →
      driver.imap.sync.snapshot_mod_seq previous status selected = .ok (.Some selected)) ∧
    (¬ snapshot_mod_seq_admissible previous status selected →
      driver.imap.sync.snapshot_mod_seq previous status selected = .ok .None)) ∧
  ∀ (trace : List (ModSeqReport × ModSeqReport)) (previous : ModSeqReport),
    (∀ report ∈ trace, report.1 ≠ .None ∨ report.2 ≠ .None) →
    ∃ last, trace.foldlM (apply_snapshot_mod_seq driver.imap.sync.snapshot_mod_seq) previous = .ok last ∧
      snapshot_mod_seq_rank previous ≤ snapshot_mod_seq_rank last

-- Even if all old messages survived, too few distinct arrivals cannot
-- explain EXISTS growth. Sufficient coverage does not certify completeness.
def imap_arrival_coverage_spec : Prop :=
  ∀ (before selected fetched : U32),
    driver.imap.sync.arrivals_cover_growth before selected fetched = .ok
      (decide (selected.val ≤ before.val + fetched.val))

-- Equality of UIDNEXT and HIGHESTMODSEQ cannot conceal differing counts.
-- Matching impossible counts cannot authorize the fast path either.
def imap_snapshot_counts_spec : Prop :=
  ∀ (knownExists knownUnseen reportedExists reportedUnseen : U32),
    driver.imap.sync.reported_counts_match knownExists knownUnseen reportedExists reportedUnseen = .ok
      (decide ((knownExists, knownUnseen) = (reportedExists, reportedUnseen) ∧
        reportedUnseen.val ≤ reportedExists.val))

end Engine.Spec
