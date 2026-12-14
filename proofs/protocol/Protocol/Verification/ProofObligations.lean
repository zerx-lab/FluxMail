import Protocol.Spec.Attachments

namespace Protocol

theorem finding_spec : Spec.finding_spec := by
  intro kind level
  cases kind <;> cases level <;> simp [fluxmail_proto.attachment_security.finding_policy]

theorem containment_spec : Spec.containment_spec := by
  intro kind level
  rw [finding_spec kind level]
  cases kind <;> cases level <;> simp

end Protocol
