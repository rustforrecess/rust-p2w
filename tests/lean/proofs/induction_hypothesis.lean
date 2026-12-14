-- A hypothesis about the variable moves after the induction hypothesis,
-- which becomes an implication from it.
def count (n : Int) : Int :=
  if n ≤ 0 then
    0
  else
    1 + count (n - 1)
termination_by n.toNat
decreasing_by all_goals omega

theorem count_eq (n : Int) (h : n ≥ 0) : count n = n := by
  fun_induction count n
  trace_state
  all_goals omega
