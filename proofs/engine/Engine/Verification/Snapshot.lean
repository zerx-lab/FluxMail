import Engine.Spec.Snapshot

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxmail_engine
namespace Engine

private theorem snapshot_mod_seq_step (previous status selected : Spec.ModSeqReport) :
    (Spec.snapshot_mod_seq_admissible previous status selected →
      driver.imap.sync.snapshot_mod_seq previous status selected = .ok (.Some selected)) ∧
    (¬ Spec.snapshot_mod_seq_admissible previous status selected →
      driver.imap.sync.snapshot_mod_seq previous status selected = .ok .None) := by
  cases previous <;> cases status <;> cases selected <;>
    simp [driver.imap.sync.snapshot_mod_seq, Spec.snapshot_mod_seq_admissible,
      Spec.snapshot_mod_seq_rank, RustM.ok.injEq]
  all_goals split_ifs <;> simp_all [RustM.ok.injEq]

private theorem snapshot_mod_seq_step_nonregressing (previous : Spec.ModSeqReport)
    (report : Spec.ModSeqReport × Spec.ModSeqReport)
    (present : report.1 ≠ .None ∨ report.2 ≠ .None) :
    ∃ next, Spec.apply_snapshot_mod_seq driver.imap.sync.snapshot_mod_seq previous report = .ok next ∧
      Spec.snapshot_mod_seq_rank previous ≤ Spec.snapshot_mod_seq_rank next := by
  obtain ⟨status, selected⟩ := report
  by_cases h : Spec.snapshot_mod_seq_admissible previous status selected
  · refine ⟨selected, ?_, ?_⟩
    · simp [Spec.apply_snapshot_mod_seq, (snapshot_mod_seq_step previous status selected).1 h]
    cases selected with
    | none => exact False.elim (present.elim (fun ne => ne h) (fun ne => ne rfl))
    | some _ => exact h.1
  · exact ⟨previous, by simp [Spec.apply_snapshot_mod_seq,
        (snapshot_mod_seq_step previous status selected).2 h], Nat.le_refl _⟩

theorem imap_snapshot_mod_seq_spec : Spec.imap_snapshot_mod_seq_spec := by
  refine ⟨snapshot_mod_seq_step, ?_⟩
  intro trace
  induction trace with
  | nil => exact fun previous _ => ⟨previous, rfl, Nat.le_refl _⟩
  | cons head tail ih =>
      intro previous keeps
      have first := keeps head (by simp)
      have rest : ∀ report ∈ tail, report.1 ≠ .None ∨ report.2 ≠ .None :=
        fun report mem => keeps report (List.mem_cons_of_mem head mem)
      obtain ⟨next, run, step⟩ := snapshot_mod_seq_step_nonregressing previous head first
      obtain ⟨last, finish, progress⟩ := ih next rest
      exact ⟨last, by simp [List.foldlM_cons, run, finish], Nat.le_trans step progress⟩

private theorem saturated_difference (selected before : U32) :
    (UScalar.saturating_sub selected before).val = selected.val - before.val := by
  unfold UScalar.saturating_sub
  rw [Nat.max_eq_right (Nat.zero_le _)]
  change (selected.val - before.val) % 4294967296 = _
  exact Nat.mod_eq_of_lt (lt_of_le_of_lt (Nat.sub_le _ _) selected.hmax)

theorem imap_arrival_coverage_spec : Spec.imap_arrival_coverage_spec := by
  intro before selected fetched
  have cover : selected.val - before.val ≤ fetched.val ↔ selected.val ≤ before.val + fetched.val := by
    omega
  simp [driver.imap.sync.arrivals_cover_growth, core.num.U32.saturating_sub,
    rust_primitives.arithmetic.saturating_sub_u32, saturated_difference, cover]

theorem imap_snapshot_counts_spec : Spec.imap_snapshot_counts_spec := by
  intro knownExists knownUnseen reportedExists reportedUnseen
  by_cases existsEq : knownExists = reportedExists <;>
    by_cases unseenEq : knownUnseen = reportedUnseen <;>
    by_cases possible : reportedUnseen.val ≤ reportedExists.val <;>
    simp [driver.imap.sync.reported_counts_match, existsEq, unseenEq, possible]

end Engine
