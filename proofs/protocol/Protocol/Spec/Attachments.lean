import Protocol.Extraction

open fluxmail_proto.attachment_security
namespace Protocol.Spec

-- The third bit recommends disarming content. It does not authorize transfer.
def finding_spec : Prop := ∀ kind level,
  finding_policy kind level = .ok (match kind with
    | .MalwareDetected => (true, true, true)
    | _ => (false, match level with | .Blocked => true | _ => false,
        match kind with
        | .ExternalReference | .Custom _ => false
        | .ArchiveHazard | .SteganographySuspicion | .TypeMismatch =>
          match level with | .HighRisk | .Blocked => true | _ => false
        | _ => true))

def containment_spec : Prop := ∀ kind level,
  ∃ preview transfer strip, finding_policy kind level = .ok (preview, transfer, strip) ∧
    (preview = true → transfer = true ∧ strip = true) ∧ (level = .Blocked → transfer = true)

end Protocol.Spec
