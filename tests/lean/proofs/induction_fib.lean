-- Two recursive calls: two induction hypotheses, numbered from the last
-- call (ih2✝ is for fib (x✝ - 1)).
def fib (n : Int) : Int :=
  if n ≤ 1 then
    n
  else
    fib (n - 1) + fib (n - 2)
termination_by n.toNat
decreasing_by all_goals omega

theorem fib_nonneg (n : Int) : fib n ≥ 0 ∨ n < 0 := by
  fun_induction fib n
  trace_state
  all_goals omega
