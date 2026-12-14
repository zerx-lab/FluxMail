import Engine.Spec.Wire

open Aeneas.Std fluxmail_engine
namespace Engine

theorem smtp_final_reply_spec : Spec.smtp_final_reply_spec := by
  intro R E observed transfer
  cases observed with
  | Err failure => rfl
  | Ok packet =>
    obtain ⟨code, reply⟩ := packet
    have v200 : (200#u16).val = 200 := rfl
    have v300 : (300#u16).val = 300 := rfl
    have v400 : (400#u16).val = 400 := rfl
    have v554 : (554#u16).val = 554 := rfl
    have v600 : (600#u16).val = 600 := rfl
    cases transfer <;>
      simp [submit.smtp_final_reply, Spec.smtp_observed_completion,
        UScalar.eq_equiv, v200, v300, v400, v554, v600] <;>
      split_ifs <;> (first | rfl | omega)

theorem smtp_retry_spec : Spec.smtp_retry_spec := by
  refine ⟨by simp [submit.smtp_retry_safe], ?_, ?_⟩
  · intro kind h
    cases kind <;> simp_all [submit.smtp_retry_safe]
  · intro R E observed transfer
    rw [smtp_final_reply_spec observed transfer]
    cases observed with
    | Err failure => simp [Spec.smtp_observed_completion, submit.smtp_retry_safe]
    | Ok packet =>
      obtain ⟨code, reply⟩ := packet
      cases transfer <;> simp [Spec.smtp_observed_completion] <;> split_ifs <;> simp [submit.smtp_retry_safe]

-- A server that accepted a message may lose its reply. A server that never
-- accepted the message may produce the same client-visible trace. A policy
-- seeing the same trace in those worlds cannot ensure both delivery and
-- duplicate avoidance by retrying, even if it uses every prior observation.
theorem smtp_lost_handoff_exactly_once_impossible {Trace : Type}
    (observed : Bool → Trace) (lost : observed true = observed false) :
    ¬ ∃ retry : Trace → Bool, ∀ accepted, retry (observed accepted) = !accepted := by
  rintro ⟨retry, safe⟩
  have received := safe true
  have missing := safe false
  rw [lost, missing] at received
  cases received

end Engine
