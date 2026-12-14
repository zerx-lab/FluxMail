import Engine.Extraction

open Aeneas.Std fluxmail_engine engine.outgoing
namespace Engine.Spec

-- Dispatch after a successful claim. Confirmed sends only file or finish.
-- An in-flight checkpoint never starts a new submission during normal drain.
def outbox_delivery_spec : Prop := ∀ (sending smtp : Bool),
  deliver.delivery_action .Submitted sending smtp = .ok .File ∧
  deliver.delivery_action .Submitting sending smtp = .ok .UnconfirmedSend ∧
  (∀ copy, deliver.delivery_action (.Staged copy true) sending smtp = .ok .UnconfirmedSend) ∧
  (∀ due, deliver.delivery_action (.ServerHeld due) sending smtp =
    .ok (if smtp then .File else .Complete)) ∧
  deliver.delivery_action .Ready sending smtp = .ok (if sending then .Submit .None else .File) ∧
  (∀ due, deliver.delivery_action (.LocalHold due) sending smtp =
    .ok (if sending then .Submit .None else .File)) ∧
  (∀ copy, deliver.delivery_action (.Staged copy false) sending smtp =
    .ok (if sending then .Submit (.Some copy) else .File)) ∧
  (∀ due, deliver.delivery_action (.UndoWindow due) sending smtp = .ok (.Hold due)) ∧
  (∀ submission due cancel, deliver.delivery_action (.ServerPending submission due cancel)
    sending smtp = .ok (.Reconcile submission due cancel)) ∧
  deliver.delivery_action (.Filed .None) sending smtp = .ok .Complete ∧
  deliver.delivery_action (.FiledReplacing .None) sending smtp = .ok .Complete ∧
  (∀ copy, deliver.delivery_action (.Filed (.Some copy)) sending smtp = .ok (.Cache copy)) ∧
  (∀ copy, deliver.delivery_action (.FiledReplacing (.Some copy)) sending smtp = .ok (.Cache copy)) ∧
  deliver.delivery_action (.Appending .None) sending smtp = .ok .UnconfirmedCopy ∧
  (∀ copy, deliver.delivery_action (.Appending (.Some copy)) sending smtp =
    .ok (match copy with
      | .Imap _ _ _ _ => .FindCopy copy
      | _ => .UnconfirmedCopy))

-- Explicit retry opens uncertain work while preserving any confirmed checkpoint.
def outbox_retry_spec : Prop :=
  (∀ phase scheduled sending, retry_plan phase scheduled sending false = .ok .Reject) ∧
  (∀ (sending : Bool) (scheduled : CoreModels.core.option.Option I64),
    (∀ copy, retry_plan (.Appending copy) scheduled sending true =
      .ok (.Reset (if sending then .Submitted else .Ready))) ∧
    retry_plan .Submitting scheduled sending true = .ok (.Reset (match scheduled with
      | .Some due => .UndoWindow due
      | .None => .Ready)) ∧
    (∀ copy, retry_plan (.Staged copy true) scheduled sending true = .ok (.Reset (.Staged copy false))) ∧
    (∀ copy, retry_plan (.Staged copy false) scheduled sending true = .ok .Requeue) ∧
    retry_plan .Ready scheduled sending true = .ok .Requeue ∧
    retry_plan .Submitted scheduled sending true = .ok .Requeue ∧
    (∀ copy, retry_plan (.Filed copy) scheduled sending true = .ok .Requeue) ∧
    (∀ copy, retry_plan (.FiledReplacing copy) scheduled sending true = .ok .Requeue) ∧
    (∀ due, retry_plan (.UndoWindow due) scheduled sending true = .ok .Requeue) ∧
    (∀ due, retry_plan (.LocalHold due) scheduled sending true = .ok .Requeue) ∧
    (∀ submission due cancel, retry_plan (.ServerPending submission due cancel)
      scheduled sending true = .ok .Requeue) ∧
    (∀ due, retry_plan (.ServerHeld due) scheduled sending true = .ok .Requeue))

end Engine.Spec
