import Engine.Spec.Privacy

open fluxmail_engine
namespace Engine

theorem unsubscribe_spec : Spec.unsubscribe_spec := by
  intro U M E click url mail verified
  cases verified with
  | Ok b =>
    cases b <;> cases click <;> cases url <;> cases mail <;>
      exact ⟨_, rfl, by simp [Policy.unsubscribe]⟩
  | Err _ =>
    cases click <;> cases url <;> cases mail <;>
      exact ⟨_, rfl, by simp [Policy.unsubscribe]⟩

theorem eligible_list_url_spec : Spec.eligible_list_url_spec := by
  intro U url mailOnly allowed
  cases mailOnly <;> cases allowed <;> rfl

theorem image_spec : Spec.image_spec := by
  intro https allowed once
  cases https <;> cases allowed <;> cases once <;>
    simp [sanitize.remote_mode, sanitize.load_image, Policy.image]

theorem strip_spec : Spec.strip_spec := by
  intro https
  cases https <;> rfl

end Engine
