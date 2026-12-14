import Engine.Spec.Outbox

open fluxmail_engine
namespace Engine

theorem outbox_delivery_spec : Spec.outbox_delivery_spec := by
  intro sending smtp
  cases sending <;> cases smtp <;> repeat' apply And.intro <;> intros
  all_goals first | rfl | (cases ‹storage.OutboxCopy› <;> rfl)

theorem outbox_retry_spec : Spec.outbox_retry_spec := by
  refine ⟨?_, ?_⟩
  · intro phase scheduled sending
    cases phase <;> rfl
  · intro sending scheduled
    cases sending <;> cases scheduled
    all_goals repeat' apply And.intro
    all_goals intros; rfl

end Engine
