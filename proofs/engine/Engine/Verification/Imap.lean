import Engine.Spec.Imap

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxmail_engine
namespace Engine

theorem imap_epoch_spec : Spec.imap_epoch_spec := by
  intro previous selected
  cases previous <;> simp [driver.imap.sync.same_uid_epoch]

theorem imap_uid_progress_spec : Spec.imap_uid_progress_spec := by
  intro complete previous reported fetched
  constructor
  · intro incomplete
    subst complete
    simp [driver.imap.sync.recorded_uid_next]
  · intro ready
    subst complete
    cases previous <;> cases reported <;> cases fetched <;>
      simp [driver.imap.sync.recorded_uid_next, Spec.imap_uid_rank, RustM.ok.injEq] <;>
      try split_ifs <;> simp_all [RustM.ok.injEq] <;> omega
    rename_i old listed seen
    by_cases h : listed.val < seen.val <;>
      simp [h] <;> split_ifs <;> simp_all <;> omega

end Engine
