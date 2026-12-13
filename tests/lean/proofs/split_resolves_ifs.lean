-- After `split`, Lean also replaces every `if` whose condition is written
-- exactly as a hypothesis (measured in 4.36.0). Each goal is traced.

-- A hypothesis decides the inner `if`.
example (a b : Int) (h1 : b = 0) : (if a = 0 then b else if b = 0 then b else a) = b := by
  split
  trace_state
  · rfl
  · rfl

-- ¬ and ≠ decide it the other way.
example (a b : Int) (h : ¬b = 0) : (if a = 0 then a else if b = 0 then b else a) = a := by
  split
  trace_state
  · rfl
  · rfl

example (a b : Int) (h : b ≠ 0) : (if a = 0 then a else if b = 0 then b else a) = a := by
  split
  trace_state
  · rfl
  · rfl

-- The first `if` is split even when a hypothesis decides it, and the
-- earliest hypothesis wins: both cases read b = b.
example (a b : Int) (h : b = 0) : (if b = 0 then b else a) = b := by
  split
  trace_state
  · rfl
  · rfl

-- Only the exact text counts: 0 = b leaves `if b = 0` alone.
example (a b : Int) (h1 : 0 = b) : (if a = 0 then b else if b = 0 then b else a) = b := by
  split
  trace_state
  · rfl
  · omega

-- Inequalities count too.
example (a b : Int) (h1 : b < 5) : (if a = 0 then b else if b < 5 then b else a) = b := by
  split
  trace_state
  · rfl
  · rfl

-- The split condition decides a copy of itself nested inside.
example (a b : Int) : (if a = 0 then (if a = 0 then a else b) else a) = a := by
  split
  trace_state
  · rfl
  · rfl
