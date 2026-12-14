import Engine.Extraction

open Aeneas.Std fluxmail_engine
namespace Engine.Spec

-- An absent or different UIDVALIDITY never licenses reusing incremental state.
def imap_epoch_spec : Prop :=
  ∀ (previous : CoreModels.core.option.Option U32) (selected : U32),
    driver.imap.sync.same_uid_epoch previous selected = .ok
      (match previous with
       | .None => false
       | .Some epoch => decide (epoch = selected))

-- An absent UIDNEXT ranks below every representable value, including zero.
def imap_uid_rank : CoreModels.core.option.Option U32 → Nat
  | .None => 0
  | .Some uid => uid.val + 1

-- A partial observation yields no snapshot. A complete one records the
-- greatest available same-epoch bound, or records the absence of evidence.
def imap_uid_progress_spec : Prop :=
  ∀ (complete : Bool) (previous reported fetched : CoreModels.core.option.Option U32),
    (complete = false →
      driver.imap.sync.recorded_uid_next complete previous reported fetched = .ok .None) ∧
    (complete = true → ∃ next,
      driver.imap.sync.recorded_uid_next complete previous reported fetched = .ok (.Some next) ∧
      imap_uid_rank next = max (imap_uid_rank previous)
        (max (imap_uid_rank reported) (imap_uid_rank fetched)))

end Engine.Spec
