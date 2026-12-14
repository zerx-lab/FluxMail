import Engine.Spec.Auth

open Aeneas.Std fluxmail_engine
namespace Engine

theorem grant_identity_spec : Spec.grant_identity_spec := by
  intro addressMatch google
  cases addressMatch with
  | none => rfl
  | some equal => cases equal <;> cases google <;> rfl

theorem credential_origin_spec : Spec.credential_origin_spec := by
  intro scheme host configured target
  by_cases port : configured = target <;>
    cases scheme <;> cases host <;> simp [login.credential_origin_allowed, port]

end Engine
