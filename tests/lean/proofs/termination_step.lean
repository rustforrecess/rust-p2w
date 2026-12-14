-- The step is a parameter: if it can be 0 or less, the count never ends.
def count_down (n step : Int) : Int :=
  if n ≤ 0 then 0 else 1 + count_down (n - step) step
termination_by n.toNat
decreasing_by all_goals omega
