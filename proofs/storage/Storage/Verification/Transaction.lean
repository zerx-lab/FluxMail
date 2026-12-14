import Storage.Spec.Transaction

open Aeneas.Std fluxmail_store_sqlite.migrate
namespace Storage

theorem transaction_spec : Spec.transaction_spec := by
  intro E step contacts result
  cases result with
  | Err e => rfl
  | Ok u => cases u; cases step <;> cases contacts <;> rfl

-- Disk failures, crashes and lost replies can truncate any prefix. SQLite
-- transaction atomicity is the interface hypothesis: until commit the old
-- pair survives, at an interrupted commit either whole pair can survive.
inductive Recovery where
  | rollback | persisted | unknown

def execute (contacts : Bool) : List Bool → MigrationStep → RustM Recovery
  | [], .Commit => .ok .unknown
  | [], _ => .ok .rollback
  | ok :: _, .Commit => .ok (if ok then .persisted else .unknown)
  | ok :: more, step => do
    let result ← after_step (E := Unit) step contacts (if ok then .Ok () else .Err ())
    match result with
    | .Ok next => execute contacts more next
    | .Err _ => .ok .rollback

-- The complete trace, including arbitrary observations after the first fault.
theorem recovery_cut (contacts : Bool) (trace : List Bool) :
    execute contacts trace .Schema = .ok (
      if trace.take (if contacts then 3 else 2) = List.replicate (if contacts then 3 else 2) true then
        if (trace.drop (if contacts then 3 else 2)).head? == some true then .persisted else .unknown
      else .rollback) := by
  cases contacts <;> cases trace with
  | nil => rfl
  | cons a rest =>
    cases a <;> cases rest with
    | nil => simp [execute, after_step]
    | cons b rest =>
      cases b <;> cases rest with
      | nil => simp [execute, after_step]
      | cons c rest =>
        cases c <;> cases rest with
        | nil => simp [execute, after_step]
        | cons d rest => cases d <;> simp [execute, after_step]

def recover {A B : Type} (old next : A × B) (commitSurvived : Bool) : Recovery → A × B
  | .rollback => old
  | .persisted => next
  | .unknown => if commitSurvived then next else old

theorem version_tracks_schema {A B : Type} (schema schema' : A) (version version' : B)
    (different : version ≠ version') (contacts survived : Bool) (trace : List Bool) :
    ∃ result, execute contacts trace .Schema = .ok result ∧
      let db := recover (schema, version) (schema', version') survived result
      db.2 = version' → db.1 = schema' ∧
        trace.take (if contacts then 3 else 2) = List.replicate (if contacts then 3 else 2) true := by
  rw [recovery_cut]
  refine ⟨_, rfl, ?_⟩
  split_ifs <;> cases survived <;> simp_all [recover]

end Storage
