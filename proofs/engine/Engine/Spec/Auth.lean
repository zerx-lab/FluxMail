import Engine.Extraction

open Aeneas.Std fluxmail_engine
namespace Engine.Spec

-- Input facts come from the provider's asserted email and ASCII case-insensitive
-- comparison to the account address. An alias requires a separate address check.
def grant_identity_spec : Prop := ∀ (addressMatch : CoreModels.core.option.Option Bool) (google : Bool),
  engine.authorize.grant_identity_check addressMatch google = .ok
    (match addressMatch with
     | .None => .Unidentified
     | .Some true => .Verified
     | .Some false => if google then .CheckGoogleMailAlias else .Different)

-- The connector supplies canonical scheme and host comparisons and effective
-- ports after parsing both origins. A change in any origin component forbids use.
def credential_origin_spec : Prop := ∀ (scheme host : Bool) (configured target : U16),
  login.credential_origin_allowed scheme host configured target = .ok
    (decide (scheme = true ∧ host = true ∧ configured = target))

end Engine.Spec
