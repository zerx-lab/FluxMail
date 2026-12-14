import Engine.Extraction

open Aeneas.Std fluxmail_engine
namespace Engine.Spec

-- The margin uses unbounded addition, including when it exceeds the u16 range.
def accept_code_spec : Prop := ∀ (intent inBody : Bool) (score runnerUp : U16),
  verification.accept_code intent inBody score runnerUp = .ok
    (decide (intent = true ∧ inBody = true ∧ 60 ≤ score.val ∧ runnerUp.val + 15 ≤ score.val))

end Engine.Spec
