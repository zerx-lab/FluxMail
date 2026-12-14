import Engine.Extraction

open Aeneas.Std fluxmail_engine

namespace Engine.Spec

open sanitize (Surface Target Remote ResourceAction)

def expectedResourceAction : Surface → Target → Remote → ResourceAction
  | _, .Inline, _ => .Keep
  | _, .Other, _ => .Drop
  | _, .UnsupportedRemote, .Block => .CountedDrop
  | _, .UnsupportedRemote, _ => .Drop
  | .Image, _, .Block => .CountedPlaceholder
  | _, _, .Block => .CountedDrop
  | _, _, .Strip => .Drop
  | .Stylesheet, _, .Allow => .Drop
  | _, .RemoteHttps, .Allow => .Keep
  | .Image, .RemoteInsecure, .Allow => .Placeholder
  | _, .RemoteInsecure, .Allow => .Drop

-- The HTML attribute and CSS emission paths interpret this exact decision.
-- A placeholder never emits the original source, and only a counted action
-- contributes to the blocked resource prompt.
def resource_action_spec : Prop :=
  ∀ (surface : Surface) (target : Target) (remote : Remote),
    sanitize.resource_action surface target remote = .ok (expectedResourceAction surface target remote)

def retainsResource : ResourceAction → Bool
  | .Keep => true
  | _ => false

def allowsCssTarget : Bool → Remote → Target → Bool
  | _, _, .Inline => true
  | false, .Allow, .RemoteHttps => true
  | _, _, _ => false

-- Model the declaration scanner at its URL observations, including hostile
-- classes and any number or ordering of references. An empty scan starts at
-- `.Inline`. The initial state also models the resume point within a scan.
def css_resource_sequence_spec : Prop :=
  ∀ (sheet : Bool) (remote : Remote) (initial : Target) (refs : List Target),
    (do
      let merged ← refs.foldlM sanitize.merge_css_targets initial
      let action ← sanitize.resource_action (if sheet then .Stylesheet else .StyleAttribute)
        merged remote
      RustM.ok (retainsResource action)) =
    .ok ((initial :: refs).all (allowsCssTarget sheet remote))

end Engine.Spec
