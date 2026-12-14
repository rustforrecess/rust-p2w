-- Counting up to n: the measure is the gap, (n - i).toNat, which is what
-- p2w lean chooses for this function.
def sum_range (i n : Int) : Int :=
  if i ≥ n then
    0
  else
    i + sum_range (i + 1) n
termination_by (n - i).toNat
decreasing_by
  trace_state
  all_goals omega

#eval sum_range 0 5
#eval sum_range 3 3
#eval sum_range (-2) 2
