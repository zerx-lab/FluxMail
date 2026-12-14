import Protocol.Extraction
import Policy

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

def merge_spec : Prop := ∀ current incoming : Policy.Restrictions,
  merge_restrictions current incoming = .ok (Policy.restrict current incoming)

-- A blocked finding must prevent both transfer paths even after merging
-- into a report with independent, potentially asymmetric plugin flags.
def accumulate_spec : Prop := ∀ kind (old : Policy.Restrictions),
  ∃ p s, (do
    let (preview, transfer, strip) ← finding_policy kind .Blocked
    merge_restrictions old (preview, transfer, transfer, strip)) =
    .ok (p, true, true, s)

open Aeneas.Std in
def reader_sources_spec : Prop := ∀ persistent once,
  fluxmail_proto.mail.reader_image_sources persistent once =
    .ok (if (Policy.image true persistent once).1 then
      toStr "https: fluxmail-cid: data:" else toStr "fluxmail-cid: data:")

end Protocol.Spec
