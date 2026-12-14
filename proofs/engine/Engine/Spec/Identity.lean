import Engine.Extraction

open CoreModels fluxmail_engine
namespace Engine.Spec

-- The connector supplies address-shaped values, preserving the original
-- candidate after trimming. An explicit negative or malformed flag forbids
-- both the username fallback and a second request.
def identity_claim_spec : Prop :=
  ∀ {A : Type} (flag : oauth.EmailVerification) (email username : core.option.Option A),
    oauth.select_identity_claim flag email username = .ok
      (match flag with
       | .Unverified | .Malformed => .Rejected
       | .Unspecified | .Verified =>
         match email, username with
         | .Some given, _ | .None, .Some given => .Address given
         | .None, .None => .Lookup)

-- The adapter supplies a hint only after finding it in the provider's list.
-- An unavailable hint cannot override a default or invent an address.
def yandex_identity_spec : Prop :=
  ∀ {A : Type} (owned defaultEmail listed : core.option.Option A),
    oauth.select_yandex_identity owned defaultEmail listed = .ok
      (match owned, defaultEmail with
       | .Some addr, _ | .None, .Some addr => .Some addr
       | .None, .None => listed)

-- Comparisons describe each candidate's ASCII case-insensitive equality to the
-- stored account address. The endpoint observation includes arbitrary errors.
-- The connector resolves the claim before the engine checks the chosen grant.
-- A mismatch only permits the separate Google alias check, never immediate
-- verification. TLS, JSON decoding and alias comparison are adapter boundaries.
def identity_grant_composition_spec : Prop :=
  ∀ {E : Type} (flag : oauth.EmailVerification) (email username : core.option.Option Bool)
    (endpoint : core.result.Result (core.option.Option Bool) E) (google : Bool),
    let allowed : core.result.Result (core.option.Option Bool) E := match flag with
      | .Unverified | .Malformed => .Ok .None
      | .Unspecified | .Verified =>
        match email, username with
        | .Some exact, _ | .None, .Some exact => .Ok (.Some exact)
        | .None, .None => endpoint
    (do
      let claim ← oauth.select_identity_claim flag email username
      let observed : core.result.Result (core.option.Option Bool) E := match claim with
        | .Address exact => .Ok (.Some exact)
        | .Rejected => .Ok .None
        | .Lookup => endpoint
      match observed with
      | .Ok exact =>
        let check ← engine.authorize.grant_identity_check exact google
        Aeneas.Std.RustM.ok (core.result.Result.Ok check : core.result.Result engine.authorize.GrantIdentityCheck E)
      | .Err error => Aeneas.Std.RustM.ok (.Err error)) = .ok
      (match allowed with
       | .Ok .None => .Ok .Unidentified
       | .Ok (.Some exact) => .Ok <|
           if exact then .Verified else if google then .CheckGoogleMailAlias else .Different
       | .Err error => .Err error)

end Engine.Spec
