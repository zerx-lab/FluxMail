import Engine.Spec.Backup

open Aeneas.Std fluxmail_engine engine.backup
namespace Engine

theorem backup_format_spec : Spec.backup_format_spec := by
  intro found
  simp [backup_format_supported, FORMAT]

theorem backup_identity_spec : Spec.backup_identity_spec := by
  intro I added existing
  cases added <;> cases existing <;> rfl

theorem backup_key_spec : Spec.backup_key_spec := by
  intro secret bound resolved
  cases secret <;> cases bound <;> cases resolved <;> rfl

theorem restored_scope_spec : Spec.restored_scope_spec := by
  intro T original resolved
  exact ⟨rfl, rfl⟩

end Engine
