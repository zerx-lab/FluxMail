import Storage.Extraction

open CoreModels fluxmail_store_sqlite.migrate
namespace Storage.Spec

def transaction_spec : Prop := ∀ (E : Type) step contacts (result : core.result.Result Unit E),
  after_step step contacts result = .ok (match result with
    | .Err e => .Err e
    | .Ok () => .Ok (match step with
      | .Schema => if contacts then .Backfill else .Version
      | .Backfill => .Version
      | .Version | .Commit => .Commit))

end Storage.Spec
