import Engine.Extraction

open Aeneas.Std fluxmail_engine engine.backup
namespace Engine.Spec

-- Format zero remains readable, and format one is the current layout.
def backup_format_spec : Prop := ∀ found : U32,
  backup_format_supported found = .ok (decide (found.val ≤ 1))

-- The lookup is bound to the target account by the restore caller.
-- A matching identity on an existing account is never replaced.
def backup_identity_spec : Prop := ∀ (I : Type) (added : Bool) (existing : CoreModels.core.option.Option I),
  @backup_identity_action I added existing = .ok
    (match added, existing with
     | _, .None => .Add
     | false, .Some _ => .Keep
     | true, .Some id => .Update id)

def backup_key_spec : Prop := ∀ secret bound resolved : Bool,
  backup_key_allowed secret bound resolved =
    .ok (decide (secret = true ∧ bound = true → resolved = true))

def restored_scope_spec : Prop := ∀ (T : Type) (original : T) (resolved : CoreModels.core.option.Option T),
  restored_scope original true resolved = .ok resolved ∧
  restored_scope original false resolved = .ok (.Some original)

end Engine.Spec
