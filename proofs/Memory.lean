import Lean

-- 主题和证明目标共用一条约束。两侧必须一一对应，允许重新排序。
def Aligned (keys entries : List Nat) : Prop :=
  keys.Nodup ∧ entries.Nodup ∧ ∀ k, k ∈ keys ↔ k ∈ entries

def checkPairs (keys entries : List Nat) : Bool :=
  decide keys.Nodup && decide entries.Nodup &&
    keys.all (fun k => entries.contains k) && entries.all (fun k => keys.contains k)

theorem aligned_of_check {keys entries : List Nat} (ok : checkPairs keys entries = true) :
    Aligned keys entries := by
  simp only [checkPairs, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true,
    List.contains_iff_mem] at ok
  obtain ⟨⟨⟨hk, he⟩, forward⟩, backward⟩ := ok
  exact ⟨hk, he, fun k => ⟨forward k, backward k⟩⟩

-- 模型只接收已核实的单主题决定。原位修订只换内容，主题身份不变。
def revise (k : Nat) (keep : Bool) (items : List Nat) : List Nat :=
  if keep then k :: items.filter (· != k) else items.filter (· != k)

theorem revise_mem (k x : Nat) (keep : Bool) (items : List Nat) :
    x ∈ revise k keep items ↔ if x = k then keep = true else x ∈ items := by
  by_cases h : x = k <;> cases keep <;> simp [revise, h]

theorem revise_unique (k : Nat) (keep : Bool) {items : List Nat} (h : items.Nodup) :
    (revise k keep items).Nodup := by
  cases keep <;> simp [revise] <;> exact h.filter (fun x => x != k)

theorem revise_spec {keys entries : List Nat} (h : Aligned keys entries) (k : Nat) (keep : Bool) :
    Aligned (revise k keep keys) (revise k keep entries) ∧
    (k ∈ revise k keep keys ↔ keep = true) ∧
    ∀ x, x ≠ k → (x ∈ revise k keep keys ↔ x ∈ keys) := by
  refine ⟨⟨revise_unique k keep h.1, revise_unique k keep h.2.1, ?_⟩, ?_, ?_⟩
  · intro x
    rw [revise_mem, revise_mem, h.2.2 x]
  · simp [revise_mem]
  · intro x hx
    simp [revise_mem, hx]

namespace Memory

structure Row where
  id : String
  kind : String
  summary : String
  deriving BEq

private def validDate (value : String) : Bool := Id.run do
  let [y, m, d] := value.splitOn "-" | return false
  unless y.length == 4 && m.length == 2 && d.length == 2 do return false
  let some year := y.toNat? | return false
  let some month := m.toNat? | return false
  let some day := d.toNat? | return false
  let leap := year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
  let last := match month with
    | 2 => if leap then 29 else 28
    | 4 | 6 | 9 | 11 => 30
    | _ => 31
  return 1 ≤ month && month ≤ 12 && 1 ≤ day && day ≤ last

private def readIndex (path : System.FilePath) : IO (List Row) := do
  let mut rows := []
  for line in (← IO.FS.readFile path).splitOn "\n" do
    unless line.startsWith "- " do continue
    let link :: kind :: rest := line.splitOn " · "
      | throw <| IO.userError s!"索引行格式错误 {line}"
    let [label, target] := link.splitOn "](entries/"
      | throw <| IO.userError s!"索引链接格式错误 {link}"
    let id := (label.drop 3).toString
    unless label.startsWith "- [" && target == id ++ ".md)" do
      throw <| IO.userError s!"索引链接与 ID 不一致 {link}"
    rows := ⟨id, kind, (String.intercalate " · " rest).trimAscii.toString⟩ :: rows
  return rows.reverse

private def readEntry (root path : System.FilePath) : IO Row := do
  let fail := fun msg : String => IO.userError s!"{path}: {msg}"
  let text := (← IO.FS.readFile path).replace "\r\n" "\n"
  let "---" :: lines := text.splitOn "\n" | throw (fail "缺少元数据")
  let header := lines.takeWhile (· != "---")
  let _ :: body := lines.drop header.length | throw (fail "元数据未闭合")
  let body := body.reverse.dropWhile (·.trimAscii.isEmpty)
  unless !body.isEmpty && body.length ≤ 30 do throw (fail "正文应为 1 至 30 行")
  let mut fields : Std.HashMap String String := {}
  for line in header do
    let key :: values := line.splitOn ":" | throw (fail "字段为空")
    let key := key.trimAscii.toString
    if values.isEmpty || fields.contains key then throw (fail s!"字段错误或重复 {key}")
    fields := fields.insert key (String.intercalate ":" values).trimAscii.toString
  let id := fields.getD "id" ""
  unless path.fileName == some (id ++ ".md") && (id.splitOn "-").all (fun s =>
      !s.isEmpty && s.toList.all (fun c => c.isLower || c.isDigit)) do
    throw (fail "ID 应为与文件名相同的 kebab-case")
  let kind := fields.getD "kind" ""
  unless ["decision", "constraint", "gotcha", "preference", "fact"].contains kind do
    throw (fail "未知记忆类型")
  let summary := fields.getD "summary" ""
  if summary.isEmpty then throw (fail "缺少摘要")
  unless validDate (fields.getD "verified" "") do throw (fail "核实日期无效")
  if let some ttl := fields["ttl_days"]? then
    unless ttl.toNat?.getD 0 > 0 do throw (fail "有效期应为正整数")
  let anchors := fields.getD "anchors" ""
  unless anchors.startsWith "[" && anchors.endsWith "]" do throw (fail "锚点须为行内列表")
  let paths := ((anchors.drop 1).dropEnd 1).trimAscii.toString
  unless paths.isEmpty do
    for part in paths.splitOn "," do
      let anchor := part.trimAscii.toString
      if anchor.isEmpty || anchor == "." || anchor.startsWith "/" || anchor.contains '\\' ||
          (anchor.splitOn "/").contains ".." then throw (fail s!"无效锚点 {anchor}")
      unless ← (root / anchor).pathExists do throw (fail s!"锚点不存在 {anchor}")
  return ⟨id, kind, summary⟩

-- 两侧共用同一张编号表，保留重复项和未配对项。只向证明传入自然数。
private def encode [BEq α] (left right : List α) : List Nat × List Nat :=
  let keys := left ++ right
  (left.map keys.idxOf, right.map keys.idxOf)

def snapshot (root : System.FilePath) : IO (List Nat × List Nat × List Nat × List Nat) := do
  let dir := root / ".omp/memory"
  let index ← readIndex (dir / "INDEX.md")
  let mut entries := []
  for file in ← (dir / "entries").readDir do
    if file.fileName.endsWith ".md" then
      entries := (← readEntry root file.path) :: entries
  let (ids, files) := encode (index.map Row.id) (entries.map Row.id)
  let (rows, records) := encode index entries
  for row in index ++ entries do
    unless index.contains row && entries.contains row do
      throw <| IO.userError s!"{row.id} 的索引与条目缺失或类型、摘要不一致"
  return (ids, files, rows, records)

end Memory

open Lean Elab Command in
run_cmd do
  let (ids, files, rows, records) ← Memory.snapshot "../.."
  logInfo m!"记忆 {files.length} 条"
  elabCommand (← `(theorem $(mkIdent `memoryAligned) :
    Aligned $(quote ids) $(quote files) ∧ Aligned $(quote rows) $(quote records) ∧
    $(quote files.length) ≤ 40 := by
      refine ⟨aligned_of_check ?_, aligned_of_check ?_, ?_⟩ <;> decide))
