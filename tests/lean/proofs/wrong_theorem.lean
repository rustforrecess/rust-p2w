-- A false statement: both must reject it.
def clamp (x lo hi : Int) : Int :=
  if x < lo then
    lo
  else if x > hi then
    hi
  else
    x

theorem clamp_is_identity (x lo hi : Int) (h : lo ≤ hi) : clamp x lo hi = x := by
  unfold clamp
  split <;> omega
