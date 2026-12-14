import Storage.Spec.Database

open Aeneas.Std fluxmail_store_sqlite
namespace Storage

theorem isolation_spec : Spec.isolation_spec := by
  intro source destination redundant
  cases redundant <;> simp [relocate.relocation_allowed]
  split_ifs <;> simp_all

theorem migration_spec : Spec.migration_spec := by
  intro current supported
  simp [migrate.migration_plan]
  split_ifs <;> simp_all <;> omega

end Storage
