import Engine.Extraction

open CoreModels fluxmail_engine engine.outgoing
namespace Engine.Spec

def key_write_spec : Prop := ∀ (T K E : Type) (old : core.option.Option T)
    (result : core.result.Result (core.option.Option K) E) (missing : E),
  engine.keys.key_write old result missing = .ok (match result, old with
    | .Ok (.Some _), _ => .Commit
    | .Ok .None, .None => .Remove missing
    | .Ok .None, .Some x => .Restore x missing
    | .Err e, .None => .Remove e
    | .Err e, .Some x => .Restore x e)

def cancel_spec : Prop := ∀ phase (working : Bool),
  cancellation phase working = .ok (match phase with
    | .UndoWindow _ => .Undo
    | .ServerPending _ _ _ => .RequestRemote
    | .ServerHeld _ => .Irreversible
    | .LocalHold _ | .Ready => if working then .Busy else .Undo
    | _ => if working then .Busy else .Discard)

def poll_spec : Prop := ∀ status claimed latest,
  deliver.cancel_after_poll status claimed latest = .ok (match status with
    | .Pending => match latest with | .Some true => true | _ => claimed
    | .Final | .Canceled => false)

end Engine.Spec
