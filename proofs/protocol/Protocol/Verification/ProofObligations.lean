import Protocol.Spec.Attachments

namespace Protocol

theorem finding_spec : Spec.finding_spec := by
  intro kind level
  cases kind <;> cases level <;> simp [fluxmail_proto.attachment_security.finding_policy]

theorem containment_spec : Spec.containment_spec := by
  intro kind level
  rw [finding_spec kind level]
  cases kind <;> cases level <;> simp

theorem merge_spec : Spec.merge_spec := by
  intro current incoming
  rcases current with ⟨a,b,c,d⟩
  rcases incoming with ⟨e,f,g,h⟩
  cases a <;> cases b <;> cases c <;> cases d <;>
    simp [fluxmail_proto.attachment_security.merge_restrictions, Policy.restrict]

theorem accumulate_spec : Spec.accumulate_spec := by
  intro kind old
  obtain ⟨p, t, s, result, _, blocked⟩ := containment_spec kind .Blocked
  have transfer := blocked rfl
  refine ⟨old.1 || p, old.2.2.2 || s, ?_⟩
  have merged := merge_spec old (p, true, true, s)
  simp [result, transfer, merged, Policy.restrict]

theorem reader_sources_spec : Spec.reader_sources_spec := by
  intro persistent once
  cases persistent <;> cases once <;> rfl

end Protocol
