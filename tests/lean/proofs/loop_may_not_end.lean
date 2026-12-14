-- What p2w lean writes for `i = 0` / `while i != n: i = i + 1` / `return i`.
-- If n is negative, i never reaches it and the Python loop runs forever;
-- no measure goes down, and Lean refuses the loop.
def reach.loop (n i : Int) : Int :=
  if i ≠ n then
    reach.loop n (i + 1)
  else
    i
termination_by (n - i).toNat
decreasing_by all_goals omega
