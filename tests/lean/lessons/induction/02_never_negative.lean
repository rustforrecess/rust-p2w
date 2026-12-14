-- count n is never negative, for any n. Induction follows count's own
-- branches: prove the claim for the base case, and for the recursive
-- case using the claim for the smaller call (ih1✝).
theorem count_nonneg (n : Int) : count n ≥ 0 := by
  fun_induction count n
  trace_state
  all_goals omega
