import Engine.Spec.Mail

open CoreModels Aeneas
open Aeneas.Std hiding namespace core alloc
open fluxmail_engine engine.contacts
namespace Engine

private theorem elapsed (due now : I64) :
    (IScalar.saturating_sub due now).val =
      max (-9223372036854775808) (min 9223372036854775807 (due.val - now.val)) := by
  unfold IScalar.saturating_sub
  rw [IScalar.min_def, IScalar.max_def]
  change (BitVec.ofInt 64 (max (-9223372036854775808)
    (min 9223372036854775807 (due.val - now.val)))).toInt = _
  apply BitVec.toInt_ofInt_eq_self (by decide) <;> omega

private theorem widen (n : U32) : (UScalar.hcast .I64 n).val = n.val := by
  have bound : n.val < 4294967296 := n.hmax
  rw [UScalar.hcast_val_eq]
  change Int.bmod n.val 18446744073709551616 = _
  apply Int.bmod_eq_of_le <;> omega

theorem release_spec : Spec.release_spec := by
  intro now due interval latest
  have bound : interval.val < 4294967296 := interval.hmax
  simp [submit.release_allowed, core.num.I64.saturating_sub,
    rust_primitives.arithmetic.saturating_sub_i64, core.I64.Insts.CoreConvertFromU32.from,
    elapsed, widen]
  split_ifs <;> simp_all
  omega

theorem recency_spec : Spec.recency_spec := by
  intro age
  have d4 : 4#i64 * 86400#i64 = RustM.ok 345600#i64 := by rfl
  have d14 : 14#i64 * 86400#i64 = RustM.ok 1209600#i64 := by rfl
  have d31 : 31#i64 * 86400#i64 = RustM.ok 2678400#i64 := by rfl
  have d90 : 90#i64 * 86400#i64 = RustM.ok 7776000#i64 := by rfl
  simp [recency_weight, DAY, d4, d14, d31, d90]
  split_ifs <;> rfl

end Engine
