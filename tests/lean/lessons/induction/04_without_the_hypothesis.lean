-- The same claim with no `n ≥ 0`. Lean refuses: which n breaks it? (Inside
-- the induction, n is called x✝, so the counterexample names x✝.)
theorem count_eq_all (n : Int) : count n = n := by
  fun_induction count n
  all_goals omega
