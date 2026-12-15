import Engine.Extraction
import Policy

open CoreModels fluxmail_engine
namespace Engine.Spec

-- Quantify over the actual payload types, not just whether an offer exists.
-- Whichever route wins must carry the original URL, mail or DNS error.
def unsubscribe_spec : Prop := ∀ {U M E : Type} (click : Bool) (url : core.option.Option U)
    (mail : core.option.Option M) (verified : core.result.Result Bool E),
  let hasUrl := match url with | .Some _ => true | .None => false
  let hasMail := match mail with | .Some _ => true | .None => false
  let verdict := match verified with | .Ok b => some b | .Err _ => none
  let route := Policy.unsubscribe click hasUrl hasMail verdict
  ∃ result, engine.outgoing.select_way_out click url mail verified = .ok result ∧
    match result with
    | .Ok (.OneClick u) => route = .post ∧ url = .Some u
    | .Ok (.Mail m) => route = .mail ∧ mail = .Some m
    | .Ok (.Page u unsigned) => route = .page ∧ url = .Some u ∧ unsigned = click
    | .Ok .Nothing => route = .none
    | .Err e => route = .verificationError ∧ verified = .Err e

-- Only an allowed URL in a general review survives. Never rewrite its token.
def eligible_list_url_spec : Prop := ∀ {U : Type} (url : core.option.Option U)
    (mailOnly allowed : Bool),
  engine.outgoing.eligible_list_url url mailOnly allowed =
    .ok (if allowed && !mailOnly then url else .None)

-- The first pass decides whether the view can load resources. The second pass
-- checks each classified image. Persistence is checked by the engine test.
def image_spec : Prop := ∀ https allowed once : Bool,
  (do
    let mode ← sanitize.remote_mode allowed once
    let load ← sanitize.load_image https mode
    Aeneas.Std.RustM.ok (load, allowed)) = .ok (Policy.image https allowed once)

def strip_spec : Prop := ∀ https : Bool, sanitize.load_image https .Strip = .ok false

end Engine.Spec
