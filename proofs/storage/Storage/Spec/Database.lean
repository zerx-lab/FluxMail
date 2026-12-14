import Storage.Extraction

open Aeneas.Std fluxmail_store_sqlite
namespace Storage.Spec

-- Account IDs come from the two mailbox rows in the same transaction.
def isolation_spec : Prop := ∀ (source destination : I64) (redundant : Bool),
  relocate.relocation_allowed source destination redundant =
    .ok (decide (source.val = destination.val ∧ redundant = false))

-- Includes every signed PRAGMA value. Newer databases cannot be written,
-- and an existing positive version needs an integrity check before upgrade.
def migration_spec : Prop := ∀ current supported : I64,
  (migrate.migration_plan current supported = .ok .Refuse ↔ supported.val < current.val) ∧
  (migrate.migration_plan current supported = .ok .Open ↔ current.val = supported.val) ∧
  (migrate.migration_plan current supported = .ok .Initialize ↔ current.val ≤ 0 ∧ current.val < supported.val) ∧
  (migrate.migration_plan current supported = .ok .Upgrade ↔ 0 < current.val ∧ current.val < supported.val)

end Storage.Spec
