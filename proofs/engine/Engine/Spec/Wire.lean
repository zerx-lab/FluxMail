import Engine.Extraction

open Aeneas.Std fluxmail_engine
namespace Engine.Spec

-- The leading decimal digit determines the reply class. The payload is an
-- already-decoded reply (or the transport/decoder error), not server state.
def smtp_observed_completion {R E : Type} (transfer : submit.SmtpTransfer)
    (observed : CoreModels.core.result.Result (U16 × R) E) : submit.SmtpFinalReply R E :=
  match observed with
  | .Err failure => .Unconfirmed .Unreachable (.Err failure)
  | .Ok (code, reply) =>
    let cls := code.val / 100
    if cls = 2 then .Accepted
    else if cls = 4 ∨ cls = 5 then
      match transfer with
      | .Burl => if code.val = 554 then .UrlRefused reply else .Refused reply
      | .Data | .Bdat => .Refused reply
    else .Unconfirmed .Unreachable (.Ok reply)

def smtp_final_reply_spec : Prop := ∀ {R E : Type}
    (observed : CoreModels.core.result.Result (U16 × R) E) (transfer : submit.SmtpTransfer),
  submit.smtp_final_reply observed transfer = .ok (smtp_observed_completion transfer observed)

-- The relay's retry gate must reject the failure kind returned for every
-- ambiguous final observation, including complete but non-final codes.
def smtp_retry_spec : Prop :=
  submit.smtp_retry_safe .Unreachable = .ok false ∧
  (∀ kind, kind ≠ .Unreachable → submit.smtp_retry_safe kind = .ok true) ∧
  (∀ {R E : Type} (observed : CoreModels.core.result.Result (U16 × R) E)
      (transfer : submit.SmtpTransfer),
    (do
      let outcome ← submit.smtp_final_reply observed transfer
      match outcome with
      | .Unconfirmed kind _ => submit.smtp_retry_safe kind
      | _ => .ok false) = .ok false)

end Engine.Spec
