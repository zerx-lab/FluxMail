-- These are models over already classified inputs. DNS, parsing, storage and
-- delivery of the request are outside the model.
namespace Policy

inductive Exit where
  | post | mail | page | none | verificationError
  deriving DecidableEq

def unsubscribe (oneClick url mail : Bool) (verified : Option Bool) : Exit :=
  if oneClick && url && verified == some true then .post
  else if mail then .mail
  else if oneClick && url && verified.isNone then .verificationError
  else if url then .page else .none

theorem post_gate (oneClick url mail : Bool) (verified : Option Bool) :
    unsubscribe oneClick url mail verified = .post ↔
      oneClick = true ∧ url = true ∧ verified = some true := by
  cases oneClick <;> cases url <;> cases mail <;> cases verified with
  | none => decide
  | some result => cases result <;> decide

theorem dns_failure (mail : Bool) :
    unsubscribe true true mail none = if mail then .mail else .verificationError := by
  cases mail <;> rfl

-- Policy for remote image URLs only. A one-time grant cannot change the list.
def image (https allowed once : Bool) : Bool × Bool :=
  (https && (allowed || once), allowed)

theorem image_gate (https allowed once : Bool) :
    (image https allowed once).1 = true ↔ https = true ∧ (allowed = true ∨ once = true) := by
  simp [image]

theorem one_view (https allowed : Bool) : (image https allowed true).2 = allowed := rfl

end Policy
