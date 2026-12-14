import Engine.Spec.Effects
import Engine.Verification.Outbox

open Aeneas.Std fluxmail_engine engine.outgoing
namespace Engine

theorem key_write_spec : Spec.key_write_spec := by
  intro T K E old result missing
  cases result with
  | Err e => cases old <;> rfl
  | Ok saved => cases saved <;> cases old <;> rfl

theorem cancel_spec : Spec.cancel_spec := by
  intro phase working
  cases phase <;> cases working <;> rfl

theorem poll_spec : Spec.poll_spec := by
  intro status claimed latest
  cases latest with
  | none => cases status <;> cases claimed <;> simp [deliver.cancel_after_poll]
  | some flag => cases flag <;> cases status <;> cases claimed <;> simp [deliver.cancel_after_poll]

-- The secret store may fail a compensating call. Success and failure of that
-- second write cannot turn a failed metadata change into a successful one.
def compensate {T E : Type} (new : T) (recovery : Bool) : engine.keys.KeyWrite T E →
    Option T × Option E
  | .Commit => (some new, none)
  | .Remove e => (if recovery then none else some new, some e)
  | .Restore x e => (some (if recovery then x else new), some e)

theorem failed_key_write {T K E : Type} (before : CoreModels.core.option.Option T)
    (new : T) (failure missing : E) (recovery : Bool) :
    ∃ action, engine.keys.key_write (K := K) before (.Err failure) missing = .ok action ∧
      compensate new recovery action =
        ((if recovery then (match before with | .None => none | .Some x => some x) else some new), some failure) := by
  rw [key_write_spec]
  cases before <;> cases recovery <;> exact ⟨_, rfl, rfl⟩

-- Separate the lock-protected claim, arbitrary intervening events, and the
-- second read of the same remote submission. A cancel after that read is
-- persisted for the next poll. The trace stops at a terminal server reply.
inductive PollEvent where
  | cancel | wait | restart

def duringPoll (id : alloc.string.String) (deadline : I64) (bit : Bool) : PollEvent → RustM Bool
  | .cancel => do
    let action ← cancellation (.ServerPending id deadline bit) true
    .ok (match action with | .RequestRemote => true | _ => bit)
  | .wait | .restart => .ok bit

theorem pending_delivery_chain (id : alloc.string.String) (deadline : I64) (bit : Bool)
    (events : List PollEvent) (sending smtp : Bool) :
    deliver.delivery_action (.ServerPending id deadline bit) sending smtp =
      .ok (.Reconcile id deadline bit) ∧
    ∃ latest, events.foldlM (duringPoll id deadline) bit = .ok latest ∧
      (latest = true ↔ bit = true ∨ PollEvent.cancel ∈ events) ∧
      deliver.cancel_after_poll .Pending bit (.Some latest) = .ok latest := by
  constructor
  · rfl
  · induction events generalizing bit with
    | nil => cases bit <;> exact ⟨_, rfl, by simp, by simp [deliver.cancel_after_poll]⟩
    | cons event rest ih =>
      cases event with
      | cancel =>
        obtain ⟨latest, run, flag, _⟩ := ih true
        have yes := flag.mpr (Or.inl rfl)
        subst latest
        refine ⟨true, ?_, by simp, ?_⟩
        · simp [List.foldlM_cons, duringPoll, cancellation, run]
        · cases bit <;> simp [deliver.cancel_after_poll]
      | wait | restart =>
        obtain ⟨latest, run, flag, sent⟩ := ih bit
        exact ⟨latest, by simp [List.foldlM_cons, duringPoll, run], by simpa using flag, sent⟩

end Engine
