import Engine.Spec.Code

open Aeneas.Std fluxmail_engine
namespace Engine

theorem accept_code_spec : Spec.accept_code_spec := by
  intro intent inBody score runnerUp
  have scoreFloor : (60#u16).val = 60 := rfl
  have leadFloor : (15#u16).val = 15 := rfl
  by_cases ordered : runnerUp.val ≤ score.val
  · let delta : U16 := ⟨BitVec.ofNat 16 (score.val - runnerUp.val)⟩
    have checkedSub : score - runnerUp = RustM.ok delta := by
      change UScalar.sub score runnerUp = _
      simp [UScalar.sub, not_lt.mpr ordered, delta]
    have deltaVal : delta.val = score.val - runnerUp.val := by
      change (score.val - runnerUp.val) % 65536 = _
      exact Nat.mod_eq_of_lt (lt_of_le_of_lt (Nat.sub_le _ _) score.hmax)
    have margin : 15 ≤ score.val - runnerUp.val ↔ runnerUp.val + 15 ≤ score.val := by
      omega
    by_cases enough : 60 ≤ score.val <;> cases intent <;> cases inBody <;>
      simp [verification.accept_code, scoreFloor, leadFloor, enough, ordered,
        checkedSub, deltaVal, margin]
  · have insufficient : ¬ runnerUp.val + 15 ≤ score.val := by omega
    by_cases enough : 60 ≤ score.val <;> cases intent <;> cases inBody <;>
      simp [verification.accept_code, scoreFloor, enough, ordered, insufficient]

end Engine
