-- A claim that sounds fine and is false. Lean refuses it, and says why.
theorem clamp_is_x (x lo hi : Int) : clamp x lo hi = x := by
  unfold clamp
  omega
