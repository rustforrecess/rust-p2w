-- `i = 0` then `while i != n: i = i + 1`, as p2w lean writes the loop.
-- If n is negative, i never meets it and Python loops forever. Lean
-- refuses: no measure goes down.
def reach.loop (n i : Int) : Int :=
  if i ≠ n then
    reach.loop n (i + 1)
  else
    i
termination_by (n - i).toNat
decreasing_by all_goals omega
