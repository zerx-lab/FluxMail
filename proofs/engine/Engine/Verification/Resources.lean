import Engine.Spec.Resources

open Aeneas.Std fluxmail_engine

namespace Engine

open sanitize (Target Remote)

theorem resource_action_spec : Spec.resource_action_spec := by
  intro surface target remote
  cases surface <;> cases target <;> cases remote <;>
    simp [sanitize.resource_action, sanitize.load_image, Spec.expectedResourceAction]

private theorem css_merge_allowed (sheet : Bool) (remote : Remote) (left right : Target) :
    ∃ merged, sanitize.merge_css_targets left right = .ok merged ∧
      Spec.allowsCssTarget sheet remote merged =
        (Spec.allowsCssTarget sheet remote left && Spec.allowsCssTarget sheet remote right) := by
  cases sheet <;> cases remote <;> cases left <;> cases right <;> exact ⟨_, rfl, rfl⟩

theorem css_resource_sequence_spec : Spec.css_resource_sequence_spec := by
  intro sheet remote initial refs
  induction refs generalizing initial with
  | nil =>
    cases sheet <;> cases remote <;> cases initial <;>
      simp [List.foldlM_nil, pure_tc_eq, sanitize.resource_action, sanitize.load_image,
        Spec.retainsResource, Spec.allowsCssTarget]
  | cons incoming rest ih =>
    obtain ⟨merged, hmerge, hallowed⟩ := css_merge_allowed sheet remote initial incoming
    simp only [List.foldlM_cons, hmerge, bind_tc_ok]
    rw [ih merged]
    simp only [List.all_cons, hallowed, Bool.and_assoc]

end Engine
