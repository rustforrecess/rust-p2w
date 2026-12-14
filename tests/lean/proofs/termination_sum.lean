-- Two piles, one taken from at a time: neither goes down at every call,
-- their total does. p2w lean chooses x.toNat + y.toNat for this function.
def drain (x y : Int) : Int :=
  if x ≤ 0 ∧ y ≤ 0 then
    0
  else if x > 0 then
    1 + drain (x - 1) y
  else
    1 + drain x (y - 1)
termination_by x.toNat + y.toNat
decreasing_by
  trace_state
  all_goals omega

#eval drain 3 2
#eval drain 0 4
#eval drain (-1) (-1)
