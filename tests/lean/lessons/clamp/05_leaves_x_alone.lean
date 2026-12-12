-- When x is already between lo and hi, clamp gives x back.
theorem clamp_keeps (x lo hi : Int) (h1 : lo ≤ x) (h2 : x ≤ hi) :
    clamp x lo hi = x := by
  unfold clamp
  split
  · omega
  · split
    · omega
    · rfl
