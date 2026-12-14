import Engine.Spec.Identity

open fluxmail_engine
namespace Engine

theorem identity_claim_spec : Spec.identity_claim_spec := by
  intro A flag email username
  cases flag <;> cases email <;> cases username <;> rfl

theorem yandex_identity_spec : Spec.yandex_identity_spec := by
  intro A owned defaultEmail listed
  cases owned <;> cases defaultEmail <;> rfl

theorem identity_grant_composition_spec : Spec.identity_grant_composition_spec := by
  intro E flag email username endpoint google
  cases flag <;> cases email <;> cases username <;> cases endpoint with
  | Ok observed =>
    cases observed <;> simp [oauth.select_identity_claim, engine.authorize.grant_identity_check] <;>
      split_ifs <;> simp
  | Err _ =>
    simp [oauth.select_identity_claim, engine.authorize.grant_identity_check]
    all_goals split_ifs <;> simp

end Engine
