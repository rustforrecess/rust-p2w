-- For n ≥ 0, count n is n. The hypothesis travels into the induction:
-- the smaller call gets it as a premise (x✝ - 1 ≥ 0 → ...).
theorem count_eq (n : Int) (h : n ≥ 0) : count n = n := by
  fun_induction count n
  trace_state
  all_goals omega
