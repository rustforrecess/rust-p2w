-- Two recursive calls, two goals: `omega` alone proves the first only;
-- the translator writes `all_goals omega`.
def fib (n : Int) : Int :=
  if n ≤ 1 then n else fib (n - 1) + fib (n - 2)
termination_by n.toNat
decreasing_by
  trace_state
  omega
