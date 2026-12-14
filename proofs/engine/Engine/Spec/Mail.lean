import Engine.Extraction

open Aeneas.Std fluxmail_engine
namespace Engine.Spec

-- Use unbounded integer subtraction, including when the time span exceeds i64.
def release_spec : Prop := ∀ (now due : I64) (interval : U32) (latest : I64),
  submit.release_allowed now due interval latest = .ok
    (decide (now.val < due.val ∧ due.val ≤ latest.val ∧ due.val - now.val ≤ interval.val))

def recency_spec : Prop := ∀ age : I64,
  engine.contacts.recency_weight age = .ok
    (if age.val ≤ 345600 then 100#u64 else if age.val ≤ 1209600 then 70#u64 else
     if age.val ≤ 2678400 then 50#u64 else if age.val ≤ 7776000 then 30#u64 else 10#u64)

end Engine.Spec
