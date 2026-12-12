-- This proof passes. Read the hypotheses: what has it really proved?
theorem clamp_is_42 (x lo hi : Int) (h1 : lo ≤ hi) (h2 : hi < lo) :
    clamp x lo hi = 42 := by
  omega
